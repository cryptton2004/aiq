//! What `aiq version` lists: the API version and the optional abilities.

/// The version of the JSON contract in docs/API.md; within it changes are
/// additive only.
pub const API: u32 = 1;
/// Optional abilities, so a client uses one only when it is listed. A new
/// one adds its name here and a line to the docs/API.md changelog.
pub const FEATURES: &[&str] = &[
    "serve",
    "update",
    "dashboard-controls",
    "workers",
    "delegate",
    "trials",
    "replay",
    "fair-share",
    "regate",
    "readable-waits",
    "gate-diagnosis",
    "usage-limit-hold",
    "lan",
    "project-ait",
    "machines",
    "test-keys",
    "lean-workers",
    "engine-costs",
    "role-skills",
    "delegate-queue",
    "frame-when-idle",
    "issue-waits",
    "content-allow",
    "red-triage",
    "review-lenses",
    "gate-beside-scheduling",
    "hung-gate",
    "aiq-errors",
    "review-lane-hold",
    "project-remove",
    "recheck",
    "review-read-check",
    "all-settings",
    "proof-kinds",
    "late-projects",
    "review-findings",
    "worker-faults",
    "owner-touches",
    "triage-jobs",
    "publish-record",
];
