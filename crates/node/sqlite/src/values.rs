use thinpack_engine::OpValue;
use thinpack_ops::serde::{Deserialize, Serialize};

/// A JavaScript value passed across the `node:sqlite` op boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    crate = "thinpack_ops::serde",
    tag = "k",
    content = "v",
    rename_all = "snake_case"
)]
pub(crate) enum SqlArgument {
    Null,
    Bool(bool),
    Number(f64),
    BigInt(String),
    String(String),
    Bytes(Vec<u8>),
    Callback(u32),
}

impl SqlArgument {
    pub(crate) fn to_op_value(&self) -> Option<OpValue> {
        match self {
            Self::Null => Some(OpValue::Null),
            Self::Bool(value) => Some(OpValue::Bool(*value)),
            Self::Number(value) => Some(OpValue::Number(*value)),
            Self::BigInt(text) => Some(OpValue::BigInt(text.clone())),
            Self::String(text) => Some(OpValue::Text(text.clone())),
            Self::Bytes(bytes) => Some(OpValue::Bytes(bytes.clone())),
            Self::Callback(_) => None,
        }
    }
}
