use serde::{Deserialize, Serialize};

pub const VALID_STAGES: &[&str] = &[
    "planning",
    "developing",
    "testing",
    "reviewing",
    "waiting_owner",
    "done",
];

pub const VALID_SOURCES: &[&str] = &["me", "zentao", "agent"];

pub const VALID_AGENT_STATUSES: &[&str] = &["idle", "working", "blocked"];

pub const VALID_ACTIVITY_KINDS: &[&str] = &[
    "claim",
    "stage",
    "progress",
    "log",
    "request_owner",
    "complete",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub role: String,
    pub status: String,
    pub current_task_id: Option<String>,
    pub current_task_title: Option<String>,
    pub current_task_stage: Option<String>,
    pub current_task_progress: Option<i32>,
    pub last_heartbeat_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskActivity {
    pub id: String,
    pub task_id: String,
    pub actor: String,
    pub kind: String,
    pub message: Option<String>,
    pub progress: Option<i32>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimTaskInput {
    pub task_id: String,
    pub agent: String,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateProgressInput {
    pub task_id: String,
    pub agent: String,
    #[serde(default)]
    pub progress: Option<i32>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogActivityInput {
    pub task_id: String,
    pub agent: String,
    pub message: String,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestOwnerInput {
    pub task_id: String,
    pub agent: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteTaskInput {
    pub task_id: String,
    pub agent: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatInput {
    pub agent: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub current_task_id: Option<String>,
}
