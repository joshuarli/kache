use deser::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[deser(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failed,
    SpawnFailed,
    Cancelled,
    SandboxDenied,
    DirectRequired,
}

/// The final direct compiler status stays in the build event's `exit_code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub wrapper: String,
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    pub detail: String,
}
