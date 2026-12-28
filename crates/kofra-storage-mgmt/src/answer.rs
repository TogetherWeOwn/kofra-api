use serde::{Serialize, de::DeserializeOwned, de::Error as _};
use serde_json::{Error, Value};

/// Reads an answer of the management plane. `mgmt_types` writes a nullable
/// field always, as `null`, and leaves only an optional one out. So a field
/// that the parsed answer writes as `null` and the plane did not send is
/// missing, and this is an error instead of a `None`.
pub(crate) fn read<X: DeserializeOwned + Serialize>(body: &[u8]) -> Result<X, Error> {
    let answer: X = serde_json::from_slice(body)?;
    match missing(
        &serde_json::from_slice(body)?,
        &serde_json::to_value(&answer)?,
    ) {
        Some(field) => Err(Error::custom(format!("missing field `{field}`"))),
        None => Ok(answer),
    }
}

fn missing(sent: &Value, read: &Value) -> Option<String> {
    match (sent, read) {
        (Value::Object(sent), Value::Object(read)) => {
            read.iter().find_map(|(name, value)| match sent.get(name) {
                Some(s) => missing(s, value),
                None => value.is_null().then(|| name.clone()),
            })
        }
        (Value::Array(sent), Value::Array(read)) => {
            sent.iter().zip(read).find_map(|(s, r)| missing(s, r))
        }
        _ => None,
    }
}
