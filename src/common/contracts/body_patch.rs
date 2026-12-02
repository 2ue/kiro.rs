use serde_json::Value;

#[derive(Debug, Clone)]
pub enum PatchOp {
    Set(Value),
    Remove,
}

#[derive(Debug, Clone)]
pub struct BodyPatch {
    pub pointer: String,
    pub op: PatchOp,
    pub source: &'static str,
}
