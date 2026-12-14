//! The dashboard's reads: what a page shows comes from the project as it
//! is registered now.

use crate::common::T;

/// 2026-12-14: the dashboard keeps where a project's repository is for a
/// minute (git is slow to start on Windows); the project's registration
/// must still apply at the very next request.
#[test]
fn a_re_registered_project_is_shown_under_its_new_name_at_once() {
    let t = T::tenant("reregister");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let core = s.json("/api/demo/bridge_core");
    assert_eq!(core["project"], "demo", "{core}");
    // The same folder, registered again under another name.
    assert_eq!(t.aiq(&["project", "remove", "demo"]).code, 0);
    let o = t.aiq(&["project", "add", &root, "--name", "shop"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let core = s.json("/api/shop/bridge_core");
    assert_eq!(core["project"], "shop", "{core}");
}
