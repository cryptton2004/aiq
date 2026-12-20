//! The words in a red gate's output that mean the machine failed, not the
//! change ([`crate::redgate`] decides what follows from them).

/// Words in a failing step's first error lines that mean the machine
/// failed (lower case).
///
/// No quota or rate-limit words: a gate's output is test output, and a test
/// of a rate limiter prints them. The engine never runs inside a gate, so
/// such words there are always the change's (2026-12-04).
pub const ENVIRONMENT: [&str; 11] = [
    "localdb",
    "sql server",
    "a network-related or instance-specific error",
    "error: 26 - error locating server",
    "connection refused",
    "could not connect to",
    "no space left on device",
    "there is not enough space on the disk",
    "being used by another process",
    "the process cannot access the file",
    "econnreset",
];

/// Words a test runner prints for tests that never ran (lower case). A
/// red that names no failed test and says this is never the change's:
/// tests that did not run proved nothing about it.
pub const NOT_RUN: [&str; 4] = ["notexecuted", "not executed", "were not run", "was not run"];

/// Why a red that names no failed test is the environment's: its output
/// (`text`, lower case) says tests did not run.
pub fn not_run(failed: &[String], text: &str) -> Option<String> {
    let w = NOT_RUN
        .iter()
        .find(|w| failed.is_empty() && text.contains(*w))?;
    Some(format!(
        "no test failed, but the gate says tests did not run (\"{w}\")"
    ))
}

/// The project's `environment_words`: comma-separated, trimmed, lower
/// case; empty entries dropped (an empty word would match every red).
pub fn configured(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// What the runtime or the OS prints when the machine ran out of memory
/// (lower case). A busy PC failed gates at whatever step was running with
/// these (2026-12-05); the same steps passed later with no change.
const OUT_OF_MEMORY: [(&str, &str); 6] = [
    ("system.outofmemoryexception", "out of memory"),
    ("gc heap initialization failed", "out of memory"),
    ("0x8007000e", "out of memory"),
    (
        "the paging file is too small",
        "out of memory (the paging file is too small)",
    ),
    (
        "os error 1455",
        "out of memory (the paging file is too small)",
    ),
    (
        "insufficient system resources exist",
        "out of system resources",
    ),
];

/// The first line of a failing step's own output (`lines`, in full, before
/// any shortening) where the runtime or the OS says memory ran out, as
/// `(what, line)`. A line that is a test's assertion or expectation only
/// quotes the words, so it never counts.
pub fn out_of_memory(lines: &[&str]) -> Option<(&'static str, String)> {
    lines.iter().find_map(|l| {
        let low = l.to_lowercase();
        let quoted = ["assert", "expected", "actual:", "should "]
            .iter()
            .any(|w| low.contains(w));
        if quoted {
            return None;
        }
        OUT_OF_MEMORY
            .iter()
            .find(|(w, _)| low.contains(w))
            .map(|(_, what)| (*what, l.trim().to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_running_out_of_memory_is_recognised_and_a_quote_is_not() {
        let oom = |s: &str| out_of_memory(&s.lines().collect::<Vec<_>>()).map(|(w, _)| w);
        assert_eq!(
            oom(
                "Unhandled exception. System.OutOfMemoryException: Exception of type 'System.OutOfMemoryException' was thrown."
            ),
            Some("out of memory")
        );
        assert_eq!(
            oom(
                "GC heap initialization failed with error 0x8007000E\nFailed to create CoreCLR, HRESULT: 0x8007000E"
            ),
            Some("out of memory")
        );
        assert_eq!(
            oom(
                "error: could not lock config file: The paging file is too small for this operation to complete. (os error 1455)"
            ),
            Some("out of memory (the paging file is too small)")
        );
        assert_eq!(
            oom("Insufficient system resources exist to complete the requested service."),
            Some("out of system resources")
        );
        // A test that checks an out-of-memory message only quotes it.
        assert_eq!(
            oom("Assert.Equal() Failure: Expected \"System.OutOfMemoryException\""),
            None
        );
        assert_eq!(oom("expected the paging file is too small warning"), None);
        assert_eq!(oom("error CS1503: cannot convert from 'int'"), None);
    }

    #[test]
    fn a_projects_words_and_the_gates_own_report_mark_a_machine_red() {
        use crate::diagnose::Diagnosis;
        use crate::redgate::{Class, classify_with};
        assert_eq!(
            configured(" Lock Held , ,timeout dialing"),
            vec!["lock held", "timeout dialing"]
        );
        assert!(configured(" , ").is_empty());
        let d = Diagnosis {
            step: Some("Tests".into()),
            errors: vec!["Cache: LOCK HELD by another run".into()],
            machine: None,
            evidence: Vec::new(),
        };
        let words = configured("lock held");
        let class = |w: &[String], r: Option<&str>| classify_with(&d, &[], &[], false, w, r);
        assert_eq!(class(&[], None), Class::Branch);
        assert!(matches!(class(&words, None), Class::Environment(w) if w.contains("lock held")));
        // The built-in list still counts with no words set.
        let mut built_in = d.clone();
        built_in.errors = vec!["could not connect to the database".into()];
        assert!(matches!(
            classify_with(&built_in, &[], &[], false, &[], None),
            Class::Environment(_)
        ));
        // The gate's own report comes first.
        assert!(matches!(
            class(&[], Some("the build agent lost its disk")),
            Class::Environment(w) if w.starts_with("the gate reported a machine fault: ")
        ));
    }

    #[test]
    fn tests_that_never_ran_are_the_environment_only_with_no_failed_test() {
        let text = "test (functional) notexecuted startup.timesitsphases";
        assert!(super::not_run(&[], text).is_some());
        assert_eq!(super::not_run(&["Cart.Adds".into()], text), None);
        assert_eq!(super::not_run(&[], "build failed"), None);
    }
}
