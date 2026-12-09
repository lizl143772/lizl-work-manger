pub mod db_path;
pub mod error;
pub mod integrations;
pub mod models;
pub mod services;
pub mod storage;

pub use db_path::{
    default_dev_db_path, default_release_db_path, load_configured_db_path, resolve_app_db_path,
    resolve_app_db_path_strict, DbResolveOptions, ResolvedDbPath,
};
pub use error::{Result, TodoError};
pub use integrations::{
    AdapterError, FetchedRemoteFile, RemoteFileMetadata, RemoteFilePrincipal, RemoteFileProbe,
    ZenTaoAdapter,
};
pub use models::agent::{
    AgentInfo, ClaimTaskInput, CompleteTaskInput, HeartbeatInput, LogActivityInput,
    RequestOwnerInput, TaskActivity, UpdateProgressInput,
};
pub use models::integration::{
    AppInfo, BindRemoteTaskInput, BindRemoteTaskResult, CliProbe, CreateRemoteTaskPayload,
    ExecutionInfo, IntegrationConfig, IntegrationSiteInput, McpPermissions, OperationInfo,
    PreparePublishInput, PublishFields, PublishInput, PublishPreview, PublishResult,
    RemoteFileCacheRecord, RemoteLinkInfo, RemoteRef, RemoteTaskData, RemoteTaskPage,
    RemoteTaskState, ResolveUnknownOperationInput, ResolveUnknownOperationResult, SiteConfig,
    SiteProbe, SyncInput, SyncOutcome, SyncScope, SyncStatus, ZenTaoContext,
};
pub use models::password::{
    CreatePasswordInput, PasswordCategory, PasswordEntry, PasswordPage, PasswordQuery,
    UpdatePasswordInput,
};
pub use models::project::{CreateProjectInput, Project, TaskCountsSummary, UpdateProjectInput};
pub use models::task::{
    ActivityItem, BreakdownBucket, CreateTaskInput, DailyActivity, Task, TaskPage, TaskQuery,
    TaskStats, TaskStatus,
};
pub use services::content::{AttachmentMeta, ContentFormat, ContentView};
pub use services::remote_file::{FetchedAttachment, FetchedAttachmentView};
pub use services::{
    DataSpaceSnapshot, McpRuntimeConfig, ServiceAppInfo, ServiceError, ServiceResult, SpaceBinding,
    WorkManagerService,
};
pub use storage::db::Database;
