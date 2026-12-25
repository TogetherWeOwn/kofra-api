-- Notices of security events other than removals that still have to be mailed.
-- Like account_notices, a row is written in the transaction of the change and
-- deleted once the mail is accepted, and it goes with its event. It is a table
-- of its own because code from before it mails every account_notices row as a
-- removal.
CREATE TABLE account_event_notices (
  event_id    TEXT PRIMARY KEY REFERENCES account_security_events (id) ON DELETE CASCADE,
  to_addr     TEXT,                                -- the address before a change of address, else NULL: the account's own
  detail      TEXT,                                -- what the account may no longer tell: the new address, a passkey's name, the codes left
  last_try_at INTEGER NOT NULL DEFAULT 0           -- Unix milliseconds, 0 before the first try
) STRICT, WITHOUT ROWID;
