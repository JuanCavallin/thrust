Port the alerting and notification engine of the C++ server to the Rust crate `rust/server`.

Keep the behaviour of the C++ code. Do not change the C++ sources, and add no dependency. Each module goes in
`rust/server/src/<module>.rs`, is declared in `lib.rs`, and has tests in `rust/server/tests/<module>.rs`
that port the scenarios of its C++ tests. Hidden tests call exactly the public API below; types used in
it that are not defined there come from the existing crates.

## `stdlib_parse`

It must match std::stoi on a decimal prefix with leading whitespace and a sign, and return nothing on overflow or no digits; stoll_whole accepts only a wholly numeric text.

```rust
pub fn stoi(text: &str) -> Option<i32>;
pub fn stoll_whole(text: &str) -> Option<i64>;
```

## `retention` (from server/retention.cpp, server/retention.hpp)

It must prune each kind of stored history by its configured age exactly as the C++ does.

```rust
pub fn run_retention(store: &dyn Store, now_ms: i64) -> StoreResult<()>;
```

## `runbook` (from server/runbook.cpp, server/runbook.hpp)

It must accept only the URLs the C++ accepts and resolve a runbook by agent, indicator and status in the C++ order of precedence.

```rust
pub fn is_valid_runbook_url(url: &str) -> bool;
pub fn resolve_runbook_url(store: &dyn Store, agent_id: &str, indicator: &str, status: &str) -> StoreResult<String>;
```

## `webhook` (from server/webhook_security.cpp, server/webhook_security.hpp)

It must refuse restricted addresses and malformed URLs as the C++ does, and post JSON over plain HTTP on std::net without following redirects.

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookTarget {
    pub host: String,
    pub port: u16,
    pub path: String,
}
pub fn is_restricted_ip(address: IpAddr) -> bool;
pub fn parse_webhook_url(url: &str) -> Option<WebhookTarget>;
pub fn host_header_value(host: &str, port: u16) -> String;
pub fn parse_status_line(line: &str) -> Option<i32>;
pub fn post_json(target: &WebhookTarget, body: &str, timeout: Duration) -> Option<i32>;
```

## `notification_worker` (from server/notification_worker.cpp, server/notification_worker.hpp)

It must deliver off the caller's thread with a bounded queue, retries with backoff and drainable results.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationKind {
    #[default]
    AlertWebhook,
    ReportDigest,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub kind: NotificationKind,
    pub url: String,
    pub target: WebhookTarget,
    pub body: String,
    pub tag: i64,
    pub timeout_seconds: i32,
    pub max_attempts: i32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryResult {
    pub kind: NotificationKind,
    pub tag: i64,
    pub success: bool,
    pub http_status: i32,
    pub attempts: i32,
}
pub fn is_success_status(http_status: i32) -> bool;
pub fn deliver_notification(notification: &Notification) -> i32;
pub type Deliverer = Box<dyn Fn(&Notification) -> i32 + Send + Sync + 'static>;
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub capacity: usize,
    pub retry_backoff: Duration,
}
pub struct NotificationWorker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}
// impl NotificationWorker
    pub fn new() -> Self;
// impl NotificationWorker
    pub fn with_deliverer(options: Options, deliverer: Deliverer) -> Self;
// impl NotificationWorker
    pub fn submit(&self, notification: Notification) -> bool;
// impl NotificationWorker
    pub fn drain_results(&self) -> Vec<DeliveryResult>;
// impl NotificationWorker
    pub fn pending(&self) -> usize;
// impl NotificationWorker
    pub fn dropped(&self) -> usize;
```

## `alert_pipeline` (from server/alert_pipeline.cpp, server/alert_pipeline.hpp)

It must validate, suppress, deduplicate and store an alert, then queue its webhook payload, in the C++ order.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlertRequest {
    pub agent_id: String,
    pub indicator: String,
    pub old_status: String,
    pub new_status: String,
    pub message: String,
    pub created_at: i64,
    pub deduplicate: bool,
    pub single_open_heartbeat: bool,
}
pub fn log_match_request(
    agent_id: &str,
    indicator: &str,
    severity: &str,
    path: &str,
    matched_line: &str,
    now_ms: i64,
) -> AlertRequest;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertOutcome {
    Raised,
    InvalidSeverity,
    SuppressedMaintenance,
    SuppressedSilence,
    Deduplicated,
}
pub fn is_alert_silenced(store: &dyn Store, agent_id: &str, indicator: &str, now_ms: i64) -> StoreResult<bool>;
pub fn build_webhook_payload(store: &dyn Store, alert: &AlertRecord, alert_id: i64) -> StoreResult<Value>;
pub struct AlertPipeline {
    store: Arc<dyn Store>,
    worker: Option<Arc<NotificationWorker>>,
}
// impl AlertPipeline
    pub fn new(store: Arc<dyn Store>) -> Self;
// impl AlertPipeline
    pub fn with_worker(store: Arc<dyn Store>, worker: Arc<NotificationWorker>) -> Self;
// impl AlertPipeline
    pub fn raise(&self, request: &AlertRequest) -> StoreResult<AlertOutcome>;
```

## `status_engine` (from server/status_engine.cpp, server/status_engine.hpp)

It must compute indicator status, baselines, staleness and maintenance as the C++ does and raise alerts through the pipeline.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorStatus {
    Green = 0,
    Grey = 1,
    Yellow = 2,
    Amber = 3,
    Red = 4,
    Blue = 5,
}
pub fn status_to_string(status: IndicatorStatus) -> &'static str;
pub fn status_from_string(value: &str) -> IndicatorStatus;
pub fn is_worse_status(previous: IndicatorStatus, current: IndicatorStatus) -> bool;
pub struct StatusEngine {
    store: Arc<dyn Store>,
    pipeline: Arc<AlertPipeline>,
    maintenance_marked: HashSet<String>,
    baseline_cache: HashMap<String, HashMap<String, BaselineCacheEntry>>,
    staleness_cache: HashMap<String, HashMap<String, StalenessEntry>>,
}
// impl StatusEngine
    pub fn new(store: Arc<dyn Store>) -> Self;
// impl StatusEngine
    pub fn with_pipeline(store: Arc<dyn Store>, pipeline: Arc<AlertPipeline>) -> Self;
// impl StatusEngine
    pub fn evaluate_metrics(&mut self, agent_id: &str, metrics: &SystemMetrics, timestamp_ms: i64) -> StoreResult<()>;
// impl StatusEngine
    pub fn enter_maintenance(&mut self, agent_id: &str, reason: &str, until_ms: i64, now_ms: i64) -> StoreResult<()>;
// impl StatusEngine
    pub fn pause_agent(&mut self, agent_id: &str, now_ms: i64) -> StoreResult<()>;
// impl StatusEngine
    pub fn tracked_agent_count(&self) -> usize;
// impl StatusEngine
    pub fn exit_maintenance(&mut self, agent_id: &str) -> StoreResult<()>;
// impl StatusEngine
    pub fn reconcile_maintenance(&mut self, now_ms: i64) -> StoreResult<()>;
```

## `offline_alerts` (from server/offline_alerts.cpp, server/offline_alerts.hpp)

It must mark silent agents offline, skip operator disconnects and raise one heartbeat alert each; read a malformed agents.operator_disconnected value as empty.

```rust
pub const OFFLINE_HEARTBEAT_MULTIPLE: i32 = 3;
pub fn effective_offline_timeout_seconds(offline_after_seconds: i32, heartbeat_interval_seconds: i32) -> i32;
pub struct OfflineAlerts {
    store: Arc<dyn Store>,
    pipeline: Arc<AlertPipeline>,
    default_offline_after_seconds: i32,
    operator_disconnected: BTreeSet<String>,
}
// impl OfflineAlerts
    pub fn new(store: Arc<dyn Store>, pipeline: Arc<AlertPipeline>, default_offline_after_seconds: i32) -> Self;
// impl OfflineAlerts
    pub fn mark_operator_disconnect(&mut self, agent_id: &str) -> StoreResult<()>;
// impl OfflineAlerts
    pub fn agent_seen(&mut self, agent_id: &str) -> StoreResult<()>;
// impl OfflineAlerts
    pub fn is_operator_disconnected(&self, agent_id: &str) -> bool;
// impl OfflineAlerts
    pub fn timeout_seconds_for(&self, heartbeat_interval_seconds: i32) -> StoreResult<i32>;
// impl OfflineAlerts
    pub fn detection_enabled(&self) -> StoreResult<bool>;
// impl OfflineAlerts
    pub fn mark_silent_agents_offline(&self, now_ms: i64) -> StoreResult<Vec<String>>;
// impl OfflineAlerts
    pub fn raise_for_offline_agents(&self, now_ms: i64) -> StoreResult<i32>;
```

## `command_ack` (from server/command_ack.hpp)

It must apply an acknowledged command to the offline and status engines as the C++ does.

```rust
pub fn apply_command_ack(
    store: &dyn Store,
    offline_alerts: &mut OfflineAlerts,
    status_engine: &mut StatusEngine,
    agent_id: &str,
    command_type: CommandType,
    ack_time: i64,
) -> StoreResult<()>;
```

## `report_generator` (from server/report_generator.cpp, server/report_generator.hpp)

It must build and queue the scheduled report as the C++ does, with top-5 ties sorted by agent id.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportSchedule {
    pub weekly: bool,
    pub hour: i32,
    pub day_of_week: i32,
}
pub fn build_report_json(store: &dyn Store, now_ms: i64) -> StoreResult<Value>;
pub fn build_report_notification(store: &dyn Store, now_ms: i64) -> StoreResult<Option<Notification>>;
pub fn load_report_schedule(store: &dyn Store) -> StoreResult<ReportSchedule>;
pub fn load_report_last_sent_ms(store: &dyn Store) -> StoreResult<i64>;
pub fn report_due(schedule: &ReportSchedule, last_sent_ms: i64, now_ms: i64) -> bool;
pub fn next_report_time_ms(schedule: &ReportSchedule, after_ms: i64) -> i64;
pub fn report_retry_delay_ms(failures: i32) -> i64;
```
