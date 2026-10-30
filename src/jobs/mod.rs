// src/jobs/mod.rs
pub mod repository;
pub mod scheduler;
pub mod time;
pub mod types;

pub use repository::JobRepository;
pub use scheduler::{
    JobDeliveryOutcome, JobNotificationSink, JobScheduler, RecoveryReport, TickReport,
};
pub use time::{
    compute_initial_next_run_utc, compute_next_run_after_utc, evaluate_misfire, ClockJumpDetector,
    ClockJumpEvent, MisfireDecision,
};
pub use types::{
    DeliveryDedupKey, DeliveryRecord, Job, JobActionSpec, JobApprovalPolicy, JobError, JobLease,
    JobRun, JobRunId, JobRunState, JobStatus, JobsConfig, MisfirePolicy, RecurrenceSpec,
    StandingGrantScope, WeekdaySpec,
};