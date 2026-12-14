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

/// What a test or a client prints when an operation ran past its own
/// timeout (lower case). SqlClient's "Execution Timeout Expired ... The wait
/// operation timed out" (a Win32Exception inside) was read as a process
/// that could not start (2026-12-14); it is a query that waited too long.
const TIMEOUT: [&str; 4] = [
    "timeout expired",
    "the wait operation timed out",
    "timed out after",
    "operation timed out",
];

/// Lines that quote a failure rather than report one, or report another
/// kind of failure.
fn quoted(low: &str) -> bool {
    ["assert", "expected", "actual:", "should "]
        .iter()
        .any(|w| low.contains(w))
}

/// The failing step's first timeout line, when timeouts are its only
/// failures: some line reports a timeout, and no line reports another
/// exception or a failed assertion. A test that asserts on a timeout
/// message only quotes it, so it never counts.
pub fn timeout_only(lines: &[&str]) -> Option<String> {
    let mut first = None;
    for l in lines {
        let low = l.to_lowercase();
        let timeout = TIMEOUT.iter().any(|w| low.contains(w));
        if quoted(&low) {
            return None;
        }
        if timeout {
            first.get_or_insert_with(|| l.trim().to_string());
        } else if low.contains("exception") {
            return None;
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_that_only_timed_out_is_told_from_one_that_failed() {
        let t = |s: &str| timeout_only(&s.lines().collect::<Vec<_>>());
        let sql = "Failed Db.Tests.Saves [34 s]\n  Error Message:\n   System.Data.SqlClient.SqlException : \
                   Execution Timeout Expired.  ---> System.ComponentModel.Win32Exception : The wait \
                   operation timed out.\n";
        assert!(t(sql).is_some_and(|l| l.contains("Execution Timeout Expired")));
        // Another exception beside it: not timeouts only.
        assert_eq!(t(&format!("{sql}System.NullReferenceException: x\n")), None);
        // A test that asserts on a timeout message only quotes it.
        assert_eq!(
            t("Assert.Equal() Failure: Expected \"Timeout expired\"\n"),
            None
        );
        assert_eq!(t("error CS1503: cannot convert\n"), None);
    }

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
}
