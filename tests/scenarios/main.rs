//! aiq's behaviour scenarios, in one test binary so that they all run in
//! parallel: the suite takes about as long as its slowest scenario, not the
//! sum of all of them. Each scenario runs the real `aiq` binary against a
//! temporary repository (see `common`).

mod common;

mod account_hold;
mod approve;
mod background;
mod batch;
mod broken;
mod broken_merge;
mod capacity;
mod codex;
mod comment_round;
mod commit_floor;
mod console;
mod cpu;
mod culprit;
mod dashboard;
mod deps_start;
mod effort;
mod env_hold;
mod fail_causes;
mod flake_batch;
mod flaky_bug;
mod frame_child_tier;
mod frame_needs;
mod full_run;
mod gate_next;
mod gate_rerun;
mod gate_steps;
mod gate_wait;
mod green_main;
mod install;
mod integrate;
mod land_now;
mod late_refusal;
mod lead_trial;
mod machine_red;
mod memo;
mod moves_on;
mod outside_push;
mod passes;
mod pinned_ait;
mod prepare;
mod prequeue;
mod proof_rules;
mod publish;
mod red_main_slot;
mod repro;
mod restart;
mod revert;
mod review_kinds;
mod review_tier;
mod review_waits;
mod rework;
mod rework_notes;
mod settings_fit;
mod steps;
mod submit_keys;
mod tooling;
mod tracker;
mod tracker_hold;
mod version_skew;
mod wakes;
mod workers;
