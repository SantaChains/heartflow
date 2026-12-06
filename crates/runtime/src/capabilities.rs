//! System capability matrix (roadmap §27 P4): the auditable split between
//! what the *system* guarantees and what the *agent* judges.
//!
//! The principle (§27 :628): the system owns everything the model must not be
//! able to forget or override — permissions, context selection, truncation
//! detection, structured task state. The agent owns everything that needs
//! judgment — planning, trade-offs, code changes. Prompt text describes the
//! boundary; it never enforces it. This module makes that split visible via
//! `hf capabilities` instead of leaving it as tribal knowledge.

use std::fmt::Write as _;

/// Who owns a capability. `System` guarantees are enforced in code and cannot
/// be talked around by prompt content; `Agent` judgments only have criteria,
/// never hard gates; `Shared` splits the responsibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityOwner {
    System,
    Agent,
    Shared,
}

/// One capability in the §27 matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability {
    pub name: &'static str,
    pub owner: CapabilityOwner,
    /// Where the guarantee lives in code, or `n/a` for agent-side judgment.
    pub enforced_by: &'static str,
}

/// The matrix itself. Order matters only for presentation; keep the system
/// guarantees first so `hf capabilities` reads top-down as "hard floor, then
/// judgment".
pub const CAPABILITIES: &[Capability] = &[
    Capability {
        name: "Permission gating and dangerous-command interception",
        owner: CapabilityOwner::System,
        enforced_by: "runtime/permissions.rs PermissionPolicy (Allow/Deny/Prompt + prompt gate)",
    },
    Capability {
        name: "Context selection, budget and dedup",
        owner: CapabilityOwner::System,
        enforced_by: "runtime/context_budget.rs (§27 P1 index + on-demand) + context_manifest.rs (P0 hash ledger)",
    },
    Capability {
        name: "Tool-set size does not grow the prompt linearly",
        owner: CapabilityOwner::System,
        enforced_by: "cli/tool_exec.rs deferred schemas + search_tools (§27 P2)",
    },
    Capability {
        name: "Reminder volume control (silent default, capped)",
        owner: CapabilityOwner::System,
        enforced_by: "cli/turn.rs optional_reminders cap (§27 P3)",
    },
    Capability {
        name: "Truncation and stream-fault detection",
        owner: CapabilityOwner::System,
        enforced_by: "api finish_reason/stop_reason mapping (§24 P1)",
    },
    Capability {
        name: "Task state accounting (todo ledger, missions)",
        owner: CapabilityOwner::System,
        enforced_by: "runtime todo.rs TodoLedger + mission.rs MissionLedger; projection survives compaction",
    },
    Capability {
        name: "Post-edit verification runs",
        owner: CapabilityOwner::Shared,
        enforced_by: "runtime/diagnostics.rs run_post_edit_diagnostics; agent chooses which checks matter",
    },
    Capability {
        name: "Memory writes",
        owner: CapabilityOwner::Shared,
        enforced_by: "model proposes (memory_append/memory_replace/memory_delete into persona|human|project sections, §33 P0/P1 four-op set), permission-gate user-approves, applied mutations audit into heartflow.db memory_history; /remember stays operator-owned; turn summaries are system-written and never touch MEMORY.md",
    },
    Capability {
        name: "Recall of past sessions and of compacted-out history",
        owner: CapabilityOwner::Shared,
        enforced_by: "cli/storage.rs archive_compaction writes what a compaction drops before the snapshot moves (§19 P0); cli/session_tools.rs session_search/session_read read it back on a read-only handle with bounded output (§18 S1); agent decides when to look back",
    },
    Capability {
        name: "Secure coding (injection, escaping)",
        owner: CapabilityOwner::Shared,
        enforced_by: "runtime/bash.rs is_dangerous_command gate + prompt criteria; neither alone is sufficient",
    },
    Capability {
        name: "Planning, trade-offs and code changes",
        owner: CapabilityOwner::Agent,
        enforced_by: "n/a — prompt carries criteria only; the system never plans",
    },
];

impl CapabilityOwner {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Agent => "agent",
            Self::Shared => "shared",
        }
    }
}

/// Render the matrix for `hf capabilities`. Three columns: capability, owner,
/// where the guarantee lives.
#[must_use]
pub fn render_capabilities() -> String {
    let mut out = String::from(
        "Capability matrix (§27 P4): what the system guarantees vs what the agent judges.\n\
         system = enforced in code, cannot be overridden by prompt content\n\
         shared = split responsibility   agent = criteria only, no hard gate",
    );
    for capability in CAPABILITIES {
        let _ = write!(
            out,
            "\n\n[{}] {}\n  enforced by: {}",
            capability.owner.label(),
            capability.name,
            capability.enforced_by
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{render_capabilities, CapabilityOwner, CAPABILITIES};

    #[test]
    fn matrix_covers_the_eight_s27_rows() {
        // The §27 design table lists eight capability rows; the matrix must
        // not silently drop one.
        assert!(CAPABILITIES.len() >= 8);
        let names: Vec<&str> = CAPABILITIES.iter().map(|c| c.name).collect();
        for needle in [
            "Permission gating",
            "Context selection",
            "Truncation",
            "Task state accounting",
            "Planning, trade-offs",
        ] {
            assert!(
                names.iter().any(|name| name.contains(needle)),
                "missing row: {needle}"
            );
        }
    }

    #[test]
    fn system_rows_always_carry_a_code_location() {
        for capability in CAPABILITIES {
            if capability.owner == CapabilityOwner::System {
                assert_ne!(
                    capability.enforced_by, "n/a",
                    "{} claims system enforcement without a location",
                    capability.name
                );
            }
        }
    }

    #[test]
    fn render_lists_owner_labels_and_locations() {
        let rendered = render_capabilities();
        assert!(rendered.contains("[system]"));
        assert!(rendered.contains("[agent]"));
        assert!(rendered.contains("[shared]"));
        assert!(rendered.contains("runtime/permissions.rs"));
    }
}
