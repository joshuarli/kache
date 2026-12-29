#[derive(Debug, Clone, PartialEq, Eq, deser::Serialize, deser::Deserialize)]
pub struct PortablePrediction {
    pub schema: u32,
    pub sources: Vec<Portable>,
    pub env_deps: Vec<(String, Option<Portable>)>,
    pub tree: String,
}

#[derive(Debug, Clone, PartialEq, Eq, deser::Serialize, deser::Deserialize)]
pub enum Portable {
    Literal(String),
    OutDir(String),
    Workspace(String),
    /// The bytes after `<CARGO_HOME>/registry/src`. Written only for a row
    /// that travels through the remote (`prediction_share`), so it
    /// carries no local path.
    Registry(String),
}
