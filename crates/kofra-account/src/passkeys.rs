use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    codec,
    error::{AccountError, Code, Result},
    mail,
    model::{
        ChallengePurpose, ChallengeRecord, EventKind, PasskeyRecord, PasskeyUse, SessionRecord,
        Stage,
    },
    ports::{DeletePasskey, InsertPasskey, Ports, Store},
    service::{Accounts, Client, Issued, Want, clean_name},
    webauthn::{self, Rp},
};

pub const CHALLENGE_TTL_MS: u64 = 5 * 60_000;
pub const MAX_PASSKEYS: usize = 20;
const TIMEOUT_MS: u64 = 300_000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttestationResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    attestation_object: String,
    #[serde(default)]
    #[allow(dead_code)]
    transports: Option<Vec<String>>,
    #[serde(default)]
    #[allow(dead_code)]
    authenticator_data: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    public_key: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    public_key_algorithm: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationCredential {
    id: String,
    raw_id: String,
    #[serde(rename = "type")]
    kind: String,
    response: AttestationResponse,
    #[serde(default)]
    #[allow(dead_code)]
    authenticator_attachment: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    client_extension_results: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssertionResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    authenticator_data: String,
    signature: String,
    #[serde(default)]
    user_handle: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticationCredential {
    id: String,
    raw_id: String,
    #[serde(rename = "type")]
    kind: String,
    response: AssertionResponse,
    #[serde(default)]
    #[allow(dead_code)]
    authenticator_attachment: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    client_extension_results: Option<Value>,
}

fn refused() -> AccountError {
    AccountError::new(Code::PasskeyInvalid)
}

fn decode(s: &str) -> Result<Vec<u8>> {
    codec::b64url_decode(s.trim_end_matches('=')).ok_or_else(refused)
}

fn credential_id(id: &str, raw_id: &str, kind: &str) -> Result<Vec<u8>> {
    if kind != "public-key" {
        return Err(refused());
    }
    let raw = decode(raw_id)?;
    if decode(id)? != raw || raw.is_empty() || raw.len() > webauthn::MAX_CREDENTIAL_ID {
        return Err(refused());
    }
    Ok(raw)
}

fn descriptor(p: &PasskeyRecord) -> Value {
    json!({ "type": "public-key", "id": codec::b64url(&p.credential_id) })
}

pub fn view(p: &PasskeyRecord) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "created_at": codec::rfc3339(p.created_at),
        "last_used_at": p.last_used_at.map(codec::rfc3339),
        "synced": p.backed_up,
    })
}

impl<P: Ports> Accounts<P> {
    fn rp(&self) -> Rp<'_> {
        Rp {
            id: &self.config.rp_id,
            origin: &self.config.console_origin,
        }
    }

    /// The second-step session the request carries, if any. A missing,
    /// stale or full session counts as none: a passkey sign-in never needs
    /// one, and the console forwards whatever cookie it has.
    async fn half_session(
        &self,
        token: Option<&str>,
    ) -> Result<Option<(crate::model::SessionRecord, crate::model::UserRecord)>> {
        if token.is_none() {
            return Ok(None);
        }
        match self.session(token, Want::SecondStep).await {
            Ok(x) => Ok(Some(x)),
            Err(e) if e.code == Code::SessionInvalid => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn challenge(
        &self,
        purpose: ChallengePurpose,
        user_id: Option<&str>,
    ) -> ChallengeRecord {
        let now = self.now();
        ChallengeRecord {
            id: self.id("chl"),
            purpose,
            user_id: user_id.map(str::to_owned),
            challenge: self.random(),
            created_at: now,
            expires_at: now + CHALLENGE_TTL_MS,
        }
    }

    async fn new_challenge(
        &self,
        purpose: ChallengePurpose,
        user_id: Option<&str>,
        session: Option<(&str, u64)>,
    ) -> Result<ChallengeRecord> {
        let c = self.challenge(purpose, user_id);
        let store = self.ports.store();
        store.delete_expired_challenges(c.created_at).await?;
        if !store.insert_challenge(&c, session).await? {
            return Err(Code::SessionInvalid.into());
        }
        Ok(c)
    }

    async fn take(&self, id: &str, purpose: ChallengePurpose) -> Result<ChallengeRecord> {
        if !codec::is_id(id, "chl") {
            return Err(refused());
        }
        self.ports
            .store()
            .take_challenge(id, purpose, self.now())
            .await?
            .ok_or_else(refused)
    }

    fn request_options(&self, c: &ChallengeRecord, allow: &[PasskeyRecord]) -> Value {
        json!({
            "challenge": codec::b64url(&c.challenge),
            "timeout": TIMEOUT_MS,
            "rpId": self.config.rp_id,
            "allowCredentials": allow.iter().map(descriptor).collect::<Vec<_>>(),
            "userVerification": "required",
        })
    }

    pub async fn passkey_register_begin(&self, token: Option<&str>) -> Result<(String, Value)> {
        let (s, user) = self.fresh(token).await?;
        self.limit(&format!("passkey-begin:{}", user.id), 30, 15 * 60_000)
            .await?;
        let existing = self.ports.store().passkeys(&user.id).await?;
        if existing.len() >= MAX_PASSKEYS {
            return Err(AccountError::new(Code::InvalidRequest)
                .detail("Remove a passkey you no longer use first."));
        }
        let c = self
            .new_challenge(
                ChallengePurpose::Register,
                Some(&user.id),
                Some((&s.id, s.epoch)),
            )
            .await?;
        let options = json!({
            "rp": { "id": self.config.rp_id, "name": self.config.issuer },
            "user": {
                "id": codec::b64url(&self.keys.user_handle(&user.id)),
                "name": user.email,
                "displayName": user.name,
            },
            "challenge": codec::b64url(&c.challenge),
            "pubKeyCredParams": webauthn::ALGORITHMS
                .iter()
                .map(|alg| json!({ "type": "public-key", "alg": alg }))
                .collect::<Vec<_>>(),
            "timeout": TIMEOUT_MS,
            "excludeCredentials": existing.iter().map(descriptor).collect::<Vec<_>>(),
            "authenticatorSelection": {
                "residentKey": "required",
                "requireResidentKey": true,
                "userVerification": "required",
            },
            "attestation": "none",
        });
        Ok((c.id, options))
    }

    pub async fn passkey_register_finish(
        &self,
        token: Option<&str>,
        challenge_id: &str,
        name: &str,
        credential: &RegistrationCredential,
        password: Option<&str>,
        client: &Client,
    ) -> Result<(PasskeyRecord, Option<Vec<String>>)> {
        let (session, user) = self.fresh(token).await?;
        let name = clean_name(name)?;
        self.check_first_factor_password(&session, &user, password, client)
            .await?;
        let c = self.take(challenge_id, ChallengePurpose::Register).await?;
        if c.user_id.as_deref() != Some(user.id.as_str()) {
            return Err(refused());
        }
        let raw = credential_id(&credential.id, &credential.raw_id, &credential.kind)?;
        let cdj = decode(&credential.response.client_data_json)?;
        let att = decode(&credential.response.attestation_object)?;
        let new = webauthn::verify_registration(&self.rp(), &c.challenge, &cdj, &att)
            .map_err(|_| refused())?;
        if new.credential_id != raw {
            return Err(refused());
        }
        let store = self.ports.store();
        if store.passkeys(&user.id).await?.len() >= MAX_PASSKEYS {
            return Err(AccountError::new(Code::InvalidRequest)
                .detail("Remove a passkey you no longer use first."));
        }
        let first_factor = !self.has_second_factor(&user.id).await?;
        let record = PasskeyRecord {
            id: self.id("pk"),
            user_id: user.id.clone(),
            credential_id: new.credential_id,
            public_key: new.public_key,
            alg: new.alg,
            sign_count: new.sign_count,
            backup_eligible: new.backup_eligible,
            backed_up: new.backed_up,
            name,
            created_at: self.now(),
            last_used_at: None,
        };
        let (codes, hashes) = if first_factor {
            self.make_recovery_codes(&user.id)
        } else {
            Default::default()
        };
        let codes_saved = match store
            .insert_passkey(&record, &hashes, session.epoch, &session.id, self.now())
            .await?
        {
            InsertPasskey::Created { codes_saved, .. } => codes_saved,
            InsertPasskey::Duplicate => {
                return Err(AccountError::new(Code::InvalidRequest)
                    .detail("This passkey is already registered."));
            }
            InsertPasskey::Stale => return Err(Code::SessionInvalid.into()),
        };
        if codes_saved {
            self.log_event_best_effort(&user.id, EventKind::RecoveryCodesCreated, client)
                .await;
        }
        self.log_event_best_effort(&user.id, EventKind::PasskeyAdded, client)
            .await;
        self.send(mail::notice(
            &user.email,
            &user.name,
            &format!(
                "A passkey named \"{}\" was added to your account.",
                record.name
            ),
        ))
        .await;
        Ok((record, codes_saved.then_some(codes)))
    }

    pub async fn passkey_login_begin(
        &self,
        token: Option<&str>,
        client: &Client,
    ) -> Result<(String, Value)> {
        self.limit(&Self::ip_key("passkey", client), 60, 15 * 60_000)
            .await?;
        let half = self.half_session(token).await?;
        let user_id = half.as_ref().map(|(_, u)| u.id.as_str());
        let session = half.as_ref().map(|(s, _)| (s.id.as_str(), s.epoch));
        let allow = match user_id {
            Some(u) => self.ports.store().passkeys(u).await?,
            None => Vec::new(),
        };
        // An empty list would let the browser offer any passkey of the site;
        // a second step for a user without passkeys has nothing to offer.
        if user_id.is_some() && allow.is_empty() {
            return Err(Code::NotFound.into());
        }
        let c = self
            .new_challenge(ChallengePurpose::Login, user_id, session)
            .await?;
        Ok((c.id.clone(), self.request_options(&c, &allow)))
    }

    async fn assert(
        &self,
        c: &ChallengeRecord,
        credential: &AuthenticationCredential,
        client: &Client,
    ) -> Result<PasskeyUse> {
        let raw = credential_id(&credential.id, &credential.raw_id, &credential.kind)?;
        let store = self.ports.store();
        let pk = store
            .passkey_by_credential(&raw)
            .await?
            .ok_or_else(refused)?;
        if c.user_id.as_ref().is_some_and(|u| u != &pk.user_id) {
            return Err(refused());
        }
        // A discoverable sign-in names the user only through the handle,
        // so it must be there and must be this credential's user's.
        match &credential.response.user_handle {
            Some(h) => {
                let h = decode(h)?;
                if !crate::crypto::ct_eq(&h, &self.keys.user_handle(&pk.user_id)) {
                    return Err(refused());
                }
            }
            None if c.user_id.is_none() => return Err(refused()),
            None => {}
        }
        let cdj = decode(&credential.response.client_data_json)?;
        let ad = decode(&credential.response.authenticator_data)?;
        let sig = decode(&credential.response.signature)?;
        let got =
            webauthn::verify_assertion(&self.rp(), &c.challenge, &cdj, &ad, &sig, &pk.public_key)
                .map_err(|_| refused())?;
        // Backup eligibility is fixed for a credential's lifetime (L3 §7.2).
        if got.backup_eligible != pk.backup_eligible {
            return Err(refused());
        }
        if !webauthn::counter_ok(pk.sign_count, got.sign_count) {
            self.log_event_best_effort(&pk.user_id, EventKind::PasskeyCounterRefused, client)
                .await;
            return Err(refused());
        }
        Ok(PasskeyUse {
            id: pk.id,
            user_id: pk.user_id,
            expected_count: pk.sign_count,
            sign_count: got.sign_count,
            backed_up: got.backed_up,
        })
    }

    async fn second_step_failed(&self, session: Option<&SessionRecord>, client: &Client) {
        if let Some(s) = session {
            self.log_event_best_effort(&s.user_id, EventKind::SecondStepFailed, client)
                .await;
        }
    }

    /// Records `used` to turn session `from`, or none, into `to`.
    async fn step_up_with_passkey(
        &self,
        from: Option<&SessionRecord>,
        to: &SessionRecord,
        used: &PasskeyUse,
        client: &Client,
    ) -> Result<()> {
        let receipt = self.step_receipt(&used.user_id);
        let store = self.ports.store();
        let answer = store.step_up_with_passkey(from, to, used, &receipt).await;
        if self.step_was_saved(answer, &receipt).await? {
            return Ok(());
        }
        self.second_step_failed(from, client).await;
        Err(refused())
    }

    pub async fn passkey_login_finish(
        &self,
        token: Option<&str>,
        challenge_id: &str,
        credential: &AuthenticationCredential,
        client: &Client,
    ) -> Result<Issued> {
        self.limit(&Self::ip_key("passkey-finish", client), 60, 15 * 60_000)
            .await?;
        let half = self.half_session(token).await?.map(|(s, _)| s);
        let c = self.take(challenge_id, ChallengePurpose::Login).await?;
        if let Some(h) = &half
            && c.user_id.as_deref() != Some(h.user_id.as_str())
        {
            return Err(refused());
        }
        let used = match self.assert(&c, credential, client).await {
            Ok(used) => used,
            Err(e) => {
                self.second_step_failed(half.as_ref(), client).await;
                return Err(e);
            }
        };
        let user = self.ports.store().user(&used.user_id).await?;
        let user = user
            .filter(|u| u.email_verified_at.is_some())
            .ok_or_else(refused)?;
        let (issued, full) = self.new_session(&user, Stage::Full, 2, None, client);
        self.step_up_with_passkey(half.as_ref(), &full, &used, client)
            .await?;
        self.log_event_best_effort(&user.id, EventKind::SignIn, client)
            .await;
        Ok(issued)
    }

    pub async fn passkey_reauth_begin(&self, token: Option<&str>) -> Result<(String, Value)> {
        let (s, user) = self.session(token, Want::Full).await?;
        self.limit(&format!("passkey-begin:{}", user.id), 30, 15 * 60_000)
            .await?;
        let allow = self.ports.store().passkeys(&user.id).await?;
        if allow.is_empty() {
            return Err(Code::NotFound.into());
        }
        let c = self
            .new_challenge(
                ChallengePurpose::Reauth,
                Some(&user.id),
                Some((&s.id, s.epoch)),
            )
            .await?;
        Ok((c.id.clone(), self.request_options(&c, &allow)))
    }

    pub async fn passkey_reauth_finish(
        &self,
        token: Option<&str>,
        challenge_id: &str,
        credential: &AuthenticationCredential,
        client: &Client,
    ) -> Result<u64> {
        let (s, user) = self.session(token, Want::Full).await?;
        let c = self.take(challenge_id, ChallengePurpose::Reauth).await?;
        if c.user_id.as_deref() != Some(user.id.as_str()) {
            return Err(refused());
        }
        let used = match self.assert(&c, credential, client).await {
            Ok(used) => used,
            Err(e) => {
                self.second_step_failed(Some(&s), client).await;
                return Err(e);
            }
        };
        let now = self.now();
        let stepped = SessionRecord {
            level: 2,
            step_at: now,
            last_seen_at: now,
            ..s.clone()
        };
        self.step_up_with_passkey(Some(&s), &stepped, &used, client)
            .await?;
        Ok(now)
    }

    pub async fn passkey_list(&self, token: Option<&str>) -> Result<Vec<PasskeyRecord>> {
        let (_, user) = self.session(token, Want::Full).await?;
        Ok(self.ports.store().passkeys(&user.id).await?)
    }

    pub async fn passkey_rename(
        &self,
        token: Option<&str>,
        id: &str,
        name: &str,
    ) -> Result<PasskeyRecord> {
        let (s, user) = self.full_verified(token).await?;
        let name = clean_name(name)?;
        let store = self.ports.store();
        match store
            .rename_passkey(&user.id, id, &name, s.epoch, &s.id)
            .await?
        {
            crate::ports::RenamePasskey::Renamed => {}
            crate::ports::RenamePasskey::NotFound => return Err(Code::NotFound.into()),
            crate::ports::RenamePasskey::Stale => return Err(Code::SessionInvalid.into()),
        }
        store
            .passkeys(&user.id)
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| Code::NotFound.into())
    }

    pub async fn passkey_delete(
        &self,
        token: Option<&str>,
        id: &str,
        client: &Client,
    ) -> Result<()> {
        let (s, user) = self.fresh(token).await?;
        let store = self.ports.store();
        let removed = self.event(&user.id, EventKind::PasskeyRemoved, client);
        let answered = match store.delete_passkey(id, s.epoch, &s.id, &removed).await {
            Ok(DeletePasskey::NotFound) => return Err(Code::NotFound.into()),
            Ok(DeletePasskey::Stale) => return Err(Code::SessionInvalid.into()),
            answered => answered.map(drop),
        };
        self.finish_removal(&removed, answered).await
    }
}
