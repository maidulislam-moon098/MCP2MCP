use anyhow::{Result, bail};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

pub const MAX_TEXT: usize = 64 * 1024;
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Canonical task lifecycle states (0.5 + 0.6 state machine).
/// Normalizes "canceled"/"cancelled" -> `Cancelled` and
/// "cancel_requested"/"cancellation_requested" -> `CancellationRequested`,
/// while accepting legacy spellings via `serde(alias)` and `FromStr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    PermissionNeeded,
    Queued,
    Sending,
    Accepted,
    StartingAgent,
    Running,
    Working,
    Waiting,
    WaitingForInput,
    Succeeded,
    Finished,
    Failed,
    Interrupted,
    StopRequested,
    Stopped,
    StatusUnknown,
    RecoveryRequired,
    #[serde(alias = "cancel_requested")]
    CancellationRequested,
    #[serde(alias = "canceled")]
    Cancelled,
}

impl TaskState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PermissionNeeded => "permission_needed",
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Accepted => "accepted",
            Self::StartingAgent => "starting_agent",
            Self::Running => "running",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::WaitingForInput => "waiting_for_input",
            Self::Succeeded => "succeeded",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::StopRequested => "stop_requested",
            Self::Stopped => "stopped",
            Self::StatusUnknown => "status_unknown",
            Self::RecoveryRequired => "recovery_required",
            Self::CancellationRequested => "cancellation_requested",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Finished
                | Self::Failed
                | Self::Cancelled
                | Self::Stopped
                | Self::Interrupted
                | Self::RecoveryRequired
        )
    }

    pub const fn is_cancelled(&self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::CancellationRequested | Self::StopRequested | Self::Stopped
        )
    }

    pub const fn is_running(&self) -> bool {
        matches!(self, Self::StartingAgent | Self::Running | Self::Working)
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Accepted
                | Self::StartingAgent
                | Self::Running
                | Self::Working
                | Self::CancellationRequested
                | Self::StopRequested
        )
    }

    pub const fn can_accept_followup(&self) -> bool {
        !matches!(
            self,
            Self::Cancelled
                | Self::RecoveryRequired
                | Self::CancellationRequested
                | Self::StopRequested
                | Self::Stopped
                | Self::Interrupted
        )
    }

    pub const fn is_valid_executor_update(&self) -> bool {
        matches!(
            self,
            Self::Waiting
                | Self::WaitingForInput
                | Self::Accepted
                | Self::StartingAgent
                | Self::Running
                | Self::Working
                | Self::Succeeded
                | Self::Finished
                | Self::Failed
                | Self::Interrupted
                | Self::StopRequested
                | Self::Stopped
                | Self::StatusUnknown
                | Self::Cancelled
                | Self::RecoveryRequired
        )
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskState {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "permission_needed" => Self::PermissionNeeded,
            "queued" => Self::Queued,
            "sending" => Self::Sending,
            "accepted" => Self::Accepted,
            "starting_agent" => Self::StartingAgent,
            "running" => Self::Running,
            "working" => Self::Working,
            "waiting" => Self::Waiting,
            "waiting_for_input" => Self::WaitingForInput,
            "succeeded" => Self::Succeeded,
            "finished" => Self::Finished,
            "failed" => Self::Failed,
            "interrupted" => Self::Interrupted,
            "stop_requested" => Self::StopRequested,
            "stopped" => Self::Stopped,
            "status_unknown" => Self::StatusUnknown,
            "recovery_required" => Self::RecoveryRequired,
            "cancellation_requested" | "cancel_requested" => Self::CancellationRequested,
            "cancelled" | "canceled" => Self::Cancelled,
            _ => bail!("invalid state: {s}"),
        })
    }
}

impl PartialEq<&str> for TaskState {
    fn eq(&self, other: &&str) -> bool {
        Self::from_str(other).is_ok_and(|parsed| parsed == *self)
    }
}

impl PartialEq<str> for TaskState {
    fn eq(&self, other: &str) -> bool {
        Self::from_str(other).is_ok_and(|parsed| parsed == *self)
    }
}

impl ToSql for TaskState {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for TaskState {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        Self::from_str(s).map_err(|e| FromSqlError::Other(e.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Inbound,
    Outbound,
}

impl Direction {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Direction {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "inbound" => Self::Inbound,
            "outbound" => Self::Outbound,
            _ => bail!("invalid direction: {s}"),
        })
    }
}

impl PartialEq<&str> for Direction {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for Direction {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl ToSql for Direction {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for Direction {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        Self::from_str(s).map_err(|e| FromSqlError::Other(e.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Submit,
    Update,
    Message,
    Cancel,
    Get,
    Chunk,
    Result,
    Status,
    #[serde(rename = "fabric/progress", alias = "progress")]
    Progress,
    #[serde(rename = "fabric/capsule", alias = "capsule")]
    Capsule,
    #[serde(rename = "fabric/card", alias = "card")]
    Card,
    #[serde(rename = "fabric/offer", alias = "offer")]
    Offer,
    #[serde(rename = "fabric/bid", alias = "bid")]
    Bid,
    #[serde(rename = "fabric/graph", alias = "graph")]
    Graph,
    #[serde(rename = "fabric/question", alias = "question")]
    Question,
    #[serde(rename = "fabric/answer", alias = "answer")]
    Answer,
    #[serde(rename = "fabric/approval_request", alias = "approval_request")]
    ApprovalRequest,
    #[serde(rename = "fabric/approval_decision", alias = "approval_decision")]
    ApprovalDecision,
    #[serde(rename = "fabric/artifact_offer", alias = "artifact_offer")]
    ArtifactOffer,
    #[serde(rename = "fabric/handoff_prepare", alias = "handoff_prepare")]
    HandoffPrepare,
    #[serde(rename = "fabric/handoff_ready", alias = "handoff_ready")]
    HandoffReady,
    #[serde(rename = "fabric/handoff_barrier", alias = "handoff_barrier")]
    HandoffBarrier,
    #[serde(rename = "fabric/handoff_ack", alias = "handoff_ack")]
    HandoffAck,
    #[serde(rename = "fabric/handoff_installed", alias = "handoff_installed")]
    HandoffInstalled,
    #[serde(rename = "fabric/handoff_commit", alias = "handoff_commit")]
    HandoffCommit,
    #[serde(rename = "fabric/collaboration_end", alias = "collaboration_end")]
    CollaborationEnd,
    #[serde(rename = "fabric/collaboration_lease", alias = "collaboration_lease")]
    CollaborationLease,
    TerminalOpen,
    TerminalRead,
    TerminalInput,
    TerminalResize,
    TerminalClose,
}

impl MessageKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::Update => "update",
            Self::Message => "message",
            Self::Cancel => "cancel",
            Self::Get => "get",
            Self::Chunk => "chunk",
            Self::Result => "result",
            Self::Status => "status",
            Self::Progress => "fabric/progress",
            Self::Capsule => "fabric/capsule",
            Self::Card => "fabric/card",
            Self::Offer => "fabric/offer",
            Self::Bid => "fabric/bid",
            Self::Graph => "fabric/graph",
            Self::Question => "fabric/question",
            Self::Answer => "fabric/answer",
            Self::ApprovalRequest => "fabric/approval_request",
            Self::ApprovalDecision => "fabric/approval_decision",
            Self::ArtifactOffer => "fabric/artifact_offer",
            Self::HandoffPrepare => "fabric/handoff_prepare",
            Self::HandoffReady => "fabric/handoff_ready",
            Self::HandoffBarrier => "fabric/handoff_barrier",
            Self::HandoffAck => "fabric/handoff_ack",
            Self::HandoffInstalled => "fabric/handoff_installed",
            Self::HandoffCommit => "fabric/handoff_commit",
            Self::CollaborationEnd => "fabric/collaboration_end",
            Self::CollaborationLease => "fabric/collaboration_lease",
            Self::TerminalOpen => "terminal_open",
            Self::TerminalRead => "terminal_read",
            Self::TerminalInput => "terminal_input",
            Self::TerminalResize => "terminal_resize",
            Self::TerminalClose => "terminal_close",
        }
    }

    pub const fn operation_grant(&self) -> Option<&'static str> {
        match self {
            Self::Submit | Self::Cancel | Self::Get => Some("tasks"),
            Self::Message | Self::Capsule | Self::Progress => Some("messages"),
            Self::Chunk | Self::ArtifactOffer => Some("artifacts"),
            Self::Question | Self::Answer => Some("questions"),
            Self::Graph | Self::Offer | Self::Bid => Some("graphs"),
            Self::HandoffPrepare
            | Self::HandoffReady
            | Self::HandoffBarrier
            | Self::HandoffAck
            | Self::HandoffInstalled
            | Self::HandoffCommit => Some("handoff"),
            _ => None,
        }
    }

    pub const fn is_fabric_protocol(&self) -> bool {
        matches!(
            self,
            Self::Progress
                | Self::Capsule
                | Self::Card
                | Self::Offer
                | Self::Bid
                | Self::Graph
                | Self::Question
                | Self::Answer
                | Self::ApprovalRequest
                | Self::ApprovalDecision
                | Self::ArtifactOffer
                | Self::HandoffPrepare
                | Self::HandoffReady
                | Self::HandoffBarrier
                | Self::HandoffAck
                | Self::HandoffInstalled
                | Self::HandoffCommit
                | Self::CollaborationEnd
                | Self::CollaborationLease
        )
    }
}

impl fmt::Display for MessageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MessageKind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "submit" => Self::Submit,
            "update" => Self::Update,
            "message" => Self::Message,
            "cancel" => Self::Cancel,
            "get" => Self::Get,
            "chunk" => Self::Chunk,
            "result" => Self::Result,
            "status" | "fabric/status" => Self::Status,
            "fabric/progress" | "progress" => Self::Progress,
            "fabric/capsule" | "capsule" => Self::Capsule,
            "fabric/card" | "card" => Self::Card,
            "fabric/offer" | "offer" => Self::Offer,
            "fabric/bid" | "bid" => Self::Bid,
            "fabric/graph" | "graph" => Self::Graph,
            "fabric/question" | "question" => Self::Question,
            "fabric/answer" | "answer" => Self::Answer,
            "fabric/approval_request" | "approval_request" => Self::ApprovalRequest,
            "fabric/approval_decision" | "approval_decision" => Self::ApprovalDecision,
            "fabric/artifact_offer" | "artifact_offer" => Self::ArtifactOffer,
            "fabric/handoff_prepare" | "handoff_prepare" => Self::HandoffPrepare,
            "fabric/handoff_ready" | "handoff_ready" => Self::HandoffReady,
            "fabric/handoff_barrier" | "handoff_barrier" => Self::HandoffBarrier,
            "fabric/handoff_ack" | "handoff_ack" => Self::HandoffAck,
            "fabric/handoff_installed" | "handoff_installed" => Self::HandoffInstalled,
            "fabric/handoff_commit" | "handoff_commit" => Self::HandoffCommit,
            "fabric/collaboration_end" | "collaboration_end" => Self::CollaborationEnd,
            "fabric/collaboration_lease" | "collaboration_lease" => Self::CollaborationLease,
            "terminal_open" => Self::TerminalOpen,
            "terminal_read" => Self::TerminalRead,
            "terminal_input" => Self::TerminalInput,
            "terminal_resize" => Self::TerminalResize,
            "terminal_close" => Self::TerminalClose,
            _ => bail!("unknown message kind: {s}"),
        })
    }
}

impl PartialEq<&str> for MessageKind {
    fn eq(&self, other: &&str) -> bool {
        Self::from_str(other).is_ok_and(|parsed| parsed == *self)
    }
}

impl PartialEq<str> for MessageKind {
    fn eq(&self, other: &str) -> bool {
        Self::from_str(other).is_ok_and(|parsed| parsed == *self)
    }
}

impl ToSql for MessageKind {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for MessageKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        Self::from_str(s).map_err(|e| FromSqlError::Other(e.into()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    A2a,
    #[serde(alias = "libp2p")]
    Legacy,
}

impl Transport {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::A2a => "a2a",
            Self::Legacy => "legacy",
        }
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Transport {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "a2a" => Self::A2a,
            "legacy" | "libp2p" => Self::Legacy,
            _ => bail!("unknown transport: {s}"),
        })
    }
}

impl PartialEq<&str> for Transport {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for Transport {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl ToSql for Transport {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for Transport {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let s = value.as_str()?;
        Self::from_str(s).map_err(|e| FromSqlError::Other(e.into()))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub peer: String,
    pub direction: Direction,
    pub project: String,
    pub objective: String,
    pub state: TaskState,
    pub result: String,
    pub session: Option<String>,
    pub workspace: Option<String>,
    pub base_revision: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub cursor: i64,
    pub task_id: String,
    pub kind: String,
    pub text: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Fabric {
        action: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    Status,
    Peers,
    Tasks,
    Delegate {
        peer: String,
        project: String,
        objective: String,
        request_id: Option<String>,
    },
    Task {
        task_id: String,
    },
    Events {
        after: Option<i64>,
        task_id: Option<String>,
    },
    Message {
        task_id: String,
        text: String,
        request_id: Option<String>,
    },
    Cancel {
        task_id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionRoute {
    Daemon,
    Pairing,
    Collaboration,
    Terminal,
    Engine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub transaction: bool,
    pub worker_allowed: bool,
    pub human_only: bool,
    pub route: ActionRoute,
}

pub fn action_policy(action: &str) -> Result<Policy> {
    let p = |transaction, worker_allowed, human_only, route| {
        Ok(Policy {
            transaction,
            worker_allowed,
            human_only,
            route,
        })
    };
    match action {
        "daemon_stop" => p(false, false, true, ActionRoute::Daemon),
        "task_reconcile" => p(false, false, false, ActionRoute::Daemon),
        "pairing_list" | "pairing_invite" | "pairing_connect" | "pairing_decide" => {
            p(false, false, true, ActionRoute::Pairing)
        }
        "collaboration_list" | "collaboration_decide" | "collaboration_control" => {
            p(false, false, true, ActionRoute::Collaboration)
        }
        "collaboration_request"
        | "collaboration_status"
        | "collaboration_delegate"
        | "collaboration_finish" => p(false, true, false, ActionRoute::Collaboration),
        "terminal_list" | "terminal_open" | "terminal_read" => {
            p(false, false, false, ActionRoute::Terminal)
        }
        "terminal_input" | "terminal_resize" | "terminal_close" => {
            p(false, false, true, ActionRoute::Terminal)
        }
        "config_get" | "config_set" | "handoff_abort" | "artifact_release" | "artifact_export"
        | "patch_apply" | "bundle_inspect" | "artifact_gc" | "task_recover" => {
            p(false, false, true, ActionRoute::Engine)
        }
        "approval_decide" => p(true, false, true, ActionRoute::Engine),
        "capsule_put" | "question" | "answer" | "artifact_offer" => {
            p(true, true, false, ActionRoute::Engine)
        }
        "child_delegate" | "children" | "task_yield" | "capsule_get" | "artifact_import"
        | "artifacts" | "jobs" | "patch_create" | "bundle_create" => {
            p(false, true, false, ActionRoute::Engine)
        }
        "graph_create" | "negotiate" => p(true, false, false, ActionRoute::Engine),
        "overview" | "task_start" | "cards" | "offers" | "offer_accept" | "graphs"
        | "graph_get" | "graph_cancel" | "handoff" | "approvals" | "transfers"
        | "transfer_pause" | "transfer_resume" => p(false, false, false, ActionRoute::Engine),
        _ => bail!("unknown fabric action {action}"),
    }
}

/// Versioned wire message. Kind determines required fields; the receiver validates
/// sender/ownership before applying it. Prost tags form the v1 wire contract.
#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
pub struct Envelope {
    #[prost(bytes = "vec", tag = "10")]
    pub data: Vec<u8>,
    #[prost(uint32, tag = "1")]
    pub version: u32,
    #[prost(string, tag = "2")]
    pub id: String,
    #[prost(string, tag = "3")]
    pub task_id: String,
    #[prost(string, tag = "4")]
    pub kind: String,
    #[prost(string, tag = "5")]
    pub project: String,
    #[prost(string, tag = "6")]
    pub text: String,
    #[prost(string, tag = "7")]
    pub state: String,
    #[prost(string, tag = "8")]
    pub workspace: String,
    #[prost(string, tag = "9")]
    pub base_revision: String,
}
impl Envelope {
    pub fn new(task_id: &str, kind: &str, text: &str) -> Self {
        Self {
            data: Vec::new(),
            version: 1,
            id: id(),
            task_id: task_id.into(),
            kind: kind.into(),
            project: String::new(),
            text: text.into(),
            state: String::new(),
            workspace: String::new(),
            base_revision: String::new(),
        }
    }

    pub fn kind_enum(&self) -> Result<MessageKind> {
        MessageKind::from_str(&self.kind)
    }

    pub fn state_enum(&self) -> Result<TaskState> {
        TaskState::from_str(&self.state)
    }
}
#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
pub struct Ack {
    #[prost(bytes = "vec", tag = "3")]
    pub data: Vec<u8>,
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(string, tag = "2")]
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_state_normalizes_legacy_spellings_and_roundtrips() -> Result<()> {
        assert_eq!(TaskState::from_str("canceled")?, TaskState::Cancelled);
        assert_eq!(TaskState::from_str("cancelled")?, TaskState::Cancelled);
        assert_eq!(
            serde_json::from_str::<TaskState>("\"canceled\"")?,
            TaskState::Cancelled
        );
        assert_eq!(
            serde_json::to_string(&TaskState::Cancelled)?,
            "\"cancelled\""
        );
        assert_eq!(
            TaskState::from_str("cancel_requested")?,
            TaskState::CancellationRequested
        );
        assert_eq!(
            TaskState::from_str("cancellation_requested")?,
            TaskState::CancellationRequested
        );
        assert_eq!(
            serde_json::from_str::<TaskState>("\"cancel_requested\"")?,
            TaskState::CancellationRequested
        );
        assert_eq!(
            serde_json::to_string(&TaskState::CancellationRequested)?,
            "\"cancellation_requested\""
        );
        for state in [
            TaskState::PermissionNeeded,
            TaskState::Queued,
            TaskState::Sending,
            TaskState::Accepted,
            TaskState::StartingAgent,
            TaskState::Running,
            TaskState::Working,
            TaskState::Waiting,
            TaskState::WaitingForInput,
            TaskState::Succeeded,
            TaskState::Finished,
            TaskState::Failed,
            TaskState::Interrupted,
            TaskState::StopRequested,
            TaskState::Stopped,
            TaskState::StatusUnknown,
            TaskState::RecoveryRequired,
            TaskState::CancellationRequested,
            TaskState::Cancelled,
        ] {
            assert_eq!(TaskState::from_str(state.as_str())?, state);
            assert_eq!(state.to_string(), state.as_str());
        }
        assert!(TaskState::Succeeded.is_terminal());
        assert!(TaskState::Finished.is_terminal());
        assert!(TaskState::Cancelled.is_terminal());
        assert!(TaskState::Cancelled.is_cancelled());
        assert!(TaskState::CancellationRequested.is_cancelled());
        assert!(TaskState::StopRequested.is_cancelled());
        assert!(TaskState::Running.is_active());
        assert!(!TaskState::Queued.is_active());
        assert!(!TaskState::Running.is_terminal());
        Ok(())
    }

    #[test]
    fn direction_message_kind_and_transport_roundtrip_sql_and_serde() -> Result<()> {
        let conn = rusqlite::Connection::open_in_memory()?;
        conn.execute_batch("CREATE TABLE t(state TEXT, dir TEXT, kind TEXT, transport TEXT);")?;
        conn.execute(
            "INSERT INTO t VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                TaskState::Working,
                Direction::Inbound,
                MessageKind::ArtifactOffer,
                Transport::A2a
            ],
        )?;
        let row: (TaskState, Direction, MessageKind, Transport) =
            conn.query_row("SELECT state, dir, kind, transport FROM t", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
        assert_eq!(row.0, TaskState::Working);
        assert_eq!(row.1, Direction::Inbound);
        assert_eq!(row.2, MessageKind::ArtifactOffer);
        assert_eq!(row.3, Transport::A2a);
        assert_eq!(
            MessageKind::from_str("artifact_offer")?,
            MessageKind::ArtifactOffer
        );
        assert_eq!(
            MessageKind::ArtifactOffer.operation_grant(),
            Some("artifacts")
        );
        Ok(())
    }
}
