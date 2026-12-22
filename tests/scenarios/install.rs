//! `aiq install`, `aiq status`, the config file, the project registry and
//! the dashboard reached from another device (`serve --lan`).
//!
//! S3 merged the eight S1 tests of this file into three (every assertion
//! kept) so the restart scenarios fit the cap of 30 (AGENTS.md §5).

use crate::common::serve::https;
use crate::common::{self, T};

#[test]
fn install_adds_the_gate_worktree_once_and_status_shows_it() {
    let t = T::new("install");
    // Before install: status of a fresh repository.
    let o = t.aiq(&["status"]);
    assert_eq!(o.code, 0);
    assert_eq!(o.json["main"]["sha"], t.main_sha());
    assert_eq!(o.json["main"]["subject"], "init");
    assert_eq!(o.json["gate_worktree"]["present"], false);
    assert_eq!(o.json["queue"], serde_json::json!([]));
    assert_eq!(o.json["run"]["stale"], true, "no aiq run has ticked yet");
    let checkout = o.json["checkout"].as_str().unwrap();
    assert_eq!(
        std::fs::canonicalize(checkout).unwrap(),
        std::fs::canonicalize(&t.repo).unwrap()
    );

    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["created"], true);
    assert!(
        o.json["scheduled_task"]
            .as_str()
            .unwrap()
            .contains("-Priority 5")
    );
    let gate = t.dir.join("demo.worktrees").join("gate");
    assert!(gate.join("a.txt").exists());
    // Detached at main; the owner's checkout is still on main.
    assert_eq!(t.git_in(&gate, &["rev-parse", "HEAD"]), t.main_sha());
    assert_eq!(t.git_in(&gate, &["branch", "--show-current"]), "");
    assert_eq!(t.git(&["branch", "--show-current"]), "main");

    let again = t.aiq(&["install"]);
    assert_eq!(again.code, 0);
    assert_eq!(again.json["created"], false);
    assert_eq!(t.aiq(&["status"]).json["gate_worktree"]["present"], true);
    // One line for a SessionStart hook: here, that aiq run never ticked.
    let o = t.aiq(&["status", "--line"]);
    assert_eq!(o.code, 0);
    assert!(
        o.json["line"]
            .as_str()
            .unwrap()
            .ends_with("aiq run has never ticked"),
        "{}",
        o.stdout
    );

    // A config file sets the worktree folder; an occupied folder is refused.
    let t = T::new("cfg");
    t.write(
        "tools/aiq/default.cfg",
        "# aiq config\nworktrees = ../wts\nengine.claude = claude -p\n",
    );
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(t.dir.join("wts").join("gate").join("a.txt").exists());
    let t = T::new("occupied");
    std::fs::create_dir_all(t.dir.join("demo.worktrees").join("gate")).unwrap();
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 4);
    assert_eq!(o.json["error"]["code"], "REFUSED");

    // aiq update: a copy of aiq takes in another aiq, keeps the one before
    // as aiq.previous, asks aiq run to restart, and rolls back. A file that
    // is not aiq, or a release whose zip does not match its sha256, changes
    // nothing.
    let x = std::env::consts::EXE_SUFFIX;
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join(format!("aiq{x}"));
    let prev = bin.join(format!("aiq.previous{x}"));
    std::fs::copy(common::BIN, &exe).unwrap();
    let cand = t.dir.join(format!("candidate{x}"));
    std::fs::copy(common::BIN, &cand).unwrap();
    let up = |args: &[&str], env: &[(&str, &str)]| {
        common::wait(common::spawn(&mut t.exe_cmd(&exe, &t.repo, args, env)))
    };
    let version = env!("CARGO_PKG_VERSION");
    let o = up(&["update", "--from", cand.to_str().unwrap()], &[]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["to"], version);
    assert!(exe.exists() && prev.exists());
    assert!(t.dir.join("aiqhome").join("restart").exists());
    let o = up(&["version"], &[]);
    assert_eq!(o.json["version"], version);
    assert!(
        o.json["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "update")
    );
    let a = t.path("a.txt");
    let o = up(&["update", "--from", a.to_str().unwrap()], &[]);
    assert_eq!(o.code, 2, "{}", o.stdout);
    assert!(
        o.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("is not aiq")
    );
    // A stand-in for GitHub's latest-release answer.
    let url = |p: &std::path::Path| {
        format!(
            "file:///{}",
            p.to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        )
    };
    let rel = t.dir.join("latest.json");
    let release = |tag: &str| {
        let zip = t.dir.join("aiq.zip");
        std::fs::write(&zip, "PK not a zip").unwrap();
        std::fs::write(
            t.dir.join("aiq.zip.sha256"),
            format!("{}  aiq.zip\n", "0".repeat(64)),
        )
        .unwrap();
        let assets = serde_json::json!([
            {"name": "aiq-windows-x64.zip", "browser_download_url": url(&zip)},
            {"name": "aiq-windows-x64.zip.sha256", "browser_download_url": url(&t.dir.join("aiq.zip.sha256"))}]);
        std::fs::write(
            &rel,
            serde_json::json!({"tag_name": tag, "assets": assets}).to_string(),
        )
        .unwrap();
    };
    let env = [("AIQ_RELEASES_URL", url(&rel))];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    release(&format!("v{version}"));
    let o = up(&["update", "--check"], &env);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["newer"], false, "{}", o.stdout);
    release("v99.0.0");
    let o = up(&["update"], &env);
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert!(
        o.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sha256")
    );
    // A real release, packed like the Release workflow packs it (aiq inside
    // a folder), with a matching sha256, installs. Its zip unpacks into a
    // folder that does not exist yet (once broken on Windows: tar -C).
    let pack = t.dir.join("pack");
    let inner = pack.join("aiq-v99.0.0-windows-x64");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::copy(common::BIN, inner.join(format!("aiq{x}"))).unwrap();
    let zip = t.dir.join("aiq.zip");
    std::fs::remove_file(&zip).unwrap();
    let packed = if cfg!(windows) {
        std::process::Command::new("tar")
            .arg("-a")
            .arg("-cf")
            .arg(&zip)
            .arg("-C")
            .arg(&pack)
            .arg("aiq-v99.0.0-windows-x64")
            .status()
    } else {
        std::process::Command::new("zip")
            .arg("-qr")
            .arg(&zip)
            .arg("aiq-v99.0.0-windows-x64")
            .current_dir(&pack)
            .status()
    };
    assert!(packed.unwrap().success());
    std::fs::write(
        t.dir.join("aiq.zip.sha256"),
        format!("{}  aiq.zip\n", sha256_of(&zip)),
    )
    .unwrap();
    let o = up(&["update"], &env);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["to"], version);
    assert!(exe.exists() && prev.exists());
    let o = up(&["update", "--rollback"], &[]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["to"], version);
    assert!(exe.exists() && prev.exists());
    assert_eq!(up(&["version"], &[]).json["version"], version);

    // One aiq per PC (2026-12-05: the dashboard ran one copy's new version
    // while aiq run restarted on another copy's old one for 12 hours). The
    // first copy that updated is the PC's aiq; a second copy is refused for
    // update, serve and run, and is told which file to use instead.
    let home = t.dir.join("aiqhome");
    let recorded = std::fs::read_to_string(home.join("installed")).unwrap();
    assert!(recorded.trim().ends_with(&format!("aiq{x}")), "{recorded}");
    let other_dir = t.dir.join("other");
    std::fs::create_dir_all(&other_dir).unwrap();
    let other = other_dir.join(format!("aiq{x}"));
    std::fs::copy(common::BIN, &other).unwrap();
    let by_other =
        |args: &[&str]| common::wait(common::spawn(&mut t.exe_cmd(&other, &t.repo, args, &[])));
    for args in [
        vec!["update", "--from", cand.to_str().unwrap()],
        vec!["serve", "--port", "0"],
        vec!["run", "--ticks", "1"],
    ] {
        let o = by_other(&args);
        assert_eq!(o.code, 4, "{args:?}: {}", o.stdout);
        assert_eq!(o.json["error"]["code"], "REFUSED");
        assert!(
            o.json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("this PC's aiq is"),
            "{}",
            o.stdout
        );
        assert!(
            o.json["error"]["next"].as_str().unwrap().contains("bin"),
            "{}",
            o.stdout
        );
    }
    assert!(!other_dir.join(format!("aiq.previous{x}")).exists());
    // `--check` only looks, so any copy may ask. It reads the same local
    // release record as above: the live release API refuses unauthenticated
    // callers past its rate limit, which turned a shared CI runner's main
    // build red (2026-12-14).
    let o = common::wait(common::spawn(&mut t.exe_cmd(
        &other,
        &t.repo,
        &["update", "--check"],
        &env,
    )));
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    // A copy inside a registered project's repository is never the PC's
    // aiq, whatever the record says.
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let inner = t.repo.join("tools").join(format!("aiq{x}"));
    std::fs::create_dir_all(inner.parent().unwrap()).unwrap();
    std::fs::copy(common::BIN, &inner).unwrap();
    let o = common::wait(common::spawn(&mut t.exe_cmd(
        &inner,
        &t.repo,
        &["run", "--ticks", "1"],
        &[],
    )));
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert!(
        o.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("inside project demo"),
        "{}",
        o.stdout
    );
    // Once the recorded file is gone, the next copy becomes the PC's aiq.
    std::fs::remove_file(&exe).unwrap();
    let o = by_other(&["update", "--from", cand.to_str().unwrap()]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    let recorded = std::fs::read_to_string(home.join("installed")).unwrap();
    assert!(recorded.contains("other"), "{recorded}");
}

/// A file's sha256 in hex, from the tools every machine has.
fn sha256_of(f: &std::path::Path) -> String {
    let out = if cfg!(windows) {
        std::process::Command::new("certutil")
            .arg("-hashfile")
            .arg(f)
            .arg("SHA256")
            .output()
    } else {
        std::process::Command::new("sha256sum").arg(f).output()
    }
    .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let hex = if cfg!(windows) {
        text.lines().nth(1).unwrap_or("").replace(' ', "")
    } else {
        text.split_whitespace().next().unwrap_or("").to_string()
    };
    assert_eq!(hex.len(), 64, "{text}");
    hex.to_lowercase()
}

#[test]
fn bad_config_and_usage_exit_2() {
    let t = T::new("badcfg");
    t.write("tools/aiq/default.cfg", "mian_branch = main\n");
    let o = t.aiq(&["status"]);
    assert_eq!(o.code, 2);
    assert_eq!(o.json["error"]["code"], "CONFIG");
    assert!(
        o.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mian_branch")
    );

    let t = T::new("usage");
    assert_eq!(t.aiq(&["status", "--config", "missing.cfg"]).code, 2);
    let empty = t.dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let o = t.aiq_in(&empty, &["status", "--repo", &empty.to_string_lossy()]);
    assert_eq!(o.code, 2, "{}", o.stdout);
    assert_eq!(t.aiq(&["frobnicate"]).code, 2);
    assert_eq!(t.aiq(&["status", "--bogus"]).code, 2);
    let v = t.aiq(&["version"]).json;
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    // The contract a client checks before it relies on anything optional.
    assert_eq!(v["api"], 1, "{v}");
    assert!(v["schema"].as_u64().is_some_and(|s| s > 0), "{v}");
    assert!(
        v["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == "serve")),
        "{v}"
    );
}

#[test]
fn projects_are_registered_and_reached_by_name() {
    let t = T::new("registry");
    let root = t.repo.to_string_lossy().to_string();
    let o = t.aiq(&["project", "add", &root, "--name", "demo", "--weight", "2"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let o = t.aiq(&["project", "list"]);
    assert_eq!(o.json["projects"][0]["name"], "demo");
    assert_eq!(o.json["projects"][0]["weight"], 2);
    // From anywhere, by name; status names the project.
    let o = t.aiq_in(&t.dir, &["status", "--project", "demo"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["project"], "demo");
    // Silence is never success: with no aiq run ticking, other commands
    // in a registered project warn on stderr.
    let o = t.aiq_in(&t.dir, &["marker", "list", "--project", "demo"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(
        o.stderr.contains("WARNING: aiq run has never ticked"),
        "{}",
        o.stderr
    );
    assert_eq!(t.aiq_in(&t.dir, &["status", "--project", "nope"]).code, 3);
    // The same folder under another name is refused.
    let o = t.aiq(&["project", "add", &root, "--name", "other"]);
    assert_eq!(o.code, 4, "{}", o.stdout);

    // One project is paused or removed without touching projects.cfg or
    // restarting aiq run (2026-12-04: undoing a project's trial meant
    // editing the registry by hand and restarting the run).
    let o = t.aiq(&["project", "pause", "demo", "--reason", "trial over"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(
        t.aiq(&["project", "list"]).json["projects"][0]["paused"],
        "trial over"
    );
    let o = t.aiq_in(&t.dir, &["status", "--project", "demo"]);
    assert!(
        o.json["paused"]
            .as_str()
            .unwrap()
            .contains("whole project is paused"),
        "{}",
        o.stdout
    );
    // A paused project is not ticked at all; resumed, it is again.
    let o = t.aiq_in(&t.dir, &["run", "--interval", "1", "--ticks", "2"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!o.stdout.contains("\"tick\":1"), "{}", o.stdout);
    assert_eq!(t.aiq(&["project", "resume", "demo"]).code, 0);
    assert!(t.aiq(&["project", "list"]).json["projects"][0]["paused"].is_null());
    // Removed while aiq run serves it: the run stops serving it at its next
    // tick (here its only project, so the run ends by itself).
    let mut run = t
        .aiq_cmd(&t.dir, &["run", "--interval", "1", "--ticks", "60"], &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let o = t.aiq(&["project", "remove", "demo"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let began = std::time::Instant::now();
    let ended = loop {
        if let Some(s) = run.try_wait().unwrap() {
            break Some(s);
        }
        if began.elapsed().as_secs() > 20 {
            let _ = run.kill();
            let _ = run.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(
        ended.is_some_and(|s| s.success()),
        "aiq run kept serving it"
    );
    assert!(
        t.aiq(&["project", "list"]).json["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(t.aiq_in(&t.dir, &["status", "--project", "demo"]).code, 3);
    assert_eq!(t.aiq(&["project", "remove", "demo"]).code, 3);
    let o = t.aiq(&["project", "add", &root, "--name", "demo", "--weight", "2"]);
    assert_eq!(o.code, 0, "{}", o.stdout);

    // Registered while aiq run serves another project: the run starts
    // serving it too, with no restart (2026-12-04: a project added while a
    // run was going was never ticked until the run restarted).
    let shop = t.dir.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    t.git_in(&shop, &["init", "-q", "-b", "main"]);
    t.git_in(&shop, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let out = t.dir.join("run.out");
    let mut run = t
        .aiq_cmd(&t.dir, &["run", "--interval", "1", "--ticks", "60"], &[])
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ticked = |name: &str| {
        std::fs::read_to_string(&out)
            .unwrap_or_default()
            .contains(&format!("\"project\":\"{name}\""))
    };
    let wait_for = |what: &dyn Fn() -> bool| {
        let began = std::time::Instant::now();
        while !what() && began.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        what()
    };
    assert!(wait_for(&|| ticked("demo")), "the run never ticked demo");
    assert!(!ticked("shop"));
    let o = t.aiq(&["project", "add", &shop.to_string_lossy(), "--name", "shop"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let served = wait_for(&|| ticked("shop"));
    // Removing both ends the run by itself.
    assert_eq!(t.aiq(&["project", "remove", "shop"]).code, 0);
    assert_eq!(t.aiq(&["project", "remove", "demo"]).code, 0);
    let began = std::time::Instant::now();
    let ended = loop {
        if let Some(s) = run.try_wait().unwrap() {
            break Some(s);
        }
        if began.elapsed().as_secs() > 20 {
            let _ = run.kill();
            let _ = run.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(
        served,
        "a project registered while aiq run was going was never ticked"
    );
    assert!(ended.is_some_and(|s| s.success()), "aiq run kept going");
    let o = t.aiq(&["project", "add", &root, "--name", "demo", "--weight", "2"]);
    assert_eq!(o.code, 0, "{}", o.stdout);

    // Reached from another device too (2026-12-02: the dashboard would not
    // open from another PC at 192.168.1.49:7420). `--lan` needs the TLS
    // certificate first, and says how to make it.
    let o = t.aiq(&["serve", "--lan", "--port", "0"]);
    assert_eq!(o.code, 2, "{}", o.stdout);
    assert!(o.stdout.contains("make-cert"), "{}", o.stdout);
    let tls = t.dir.join("aiqhome").join("tls");
    std::fs::create_dir_all(&tls).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::copy(fixtures.join("lan-cert.pem"), tls.join("cert.pem")).unwrap();
    std::fs::copy(fixtures.join("lan-key.pem"), tls.join("key.pem")).unwrap();
    let o = t.aiq(&["remote", "add", "laptop"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let token = o.json["token"].as_str().unwrap().to_string();
    assert_eq!(t.aiq(&["remote", "add", "laptop"]).code, 4);
    std::fs::write(t.cfg(), "").unwrap();
    let srv = t.serve_with(&["--lan"]);
    let lan = &srv.first["lan"];
    let (port, fp) = (
        lan["port"].as_u64().unwrap() as u16,
        lan["fingerprint"].as_str().unwrap().to_string(),
    );
    // The page on this PC is unchanged.
    assert!(srv.json("/api/projects")["projects"].as_array().is_some());
    let get = |path: &str, cookie: &str| https(port, &fp, "GET", path, cookie, "");
    // Without a token: only the sign-in page.
    let r = get("/", "");
    assert_eq!(r.code, 303, "{}", r.head);
    assert!(r.head.contains("Location: /login"), "{}", r.head);
    assert_eq!(get("/api/projects", "").code, 401);
    assert!(get("/login", "").body.contains("aiq remote add"));
    let login = |tok: &str| {
        https(
            port,
            &fp,
            "POST",
            "/login",
            "Content-Type: application/x-www-form-urlencoded\r\n",
            &format!("token={tok}"),
        )
    };
    assert_eq!(login("0123456789abcdef").code, 401);
    let r = login(&token);
    assert_eq!(r.code, 303, "{}", r.head);
    assert!(
        r.head.contains("Secure; HttpOnly; SameSite=Strict"),
        "{}",
        r.head
    );
    let cookie = format!("Cookie: aiq_device={token}\r\n");
    let r = get("/api/projects", &cookie);
    assert_eq!(r.code, 200, "{}", r.body);
    assert!(r.body.contains("\"demo\""), "{}", r.body);
    assert!(get("/", &cookie).body.contains("<html"));
    // Buttons work from the page itself, never from another site.
    let act = |origin: &str| {
        https(
            port,
            &fp,
            "POST",
            "/api/demo/action",
            &format!("{cookie}X-Aiq: 1\r\nOrigin: {origin}\r\nContent-Type: application/json\r\n"),
            r#"{"do":"pause","reason":"from the laptop"}"#,
        )
    };
    assert_eq!(act("https://evil.example").code, 403);
    let r = act(&format!("https://127.0.0.1:{port}"));
    assert_eq!(r.code, 200, "{}", r.body);
    let o = t.aiq_in(&t.dir, &["status", "--project", "demo"]);
    assert!(o.stdout.contains("from the laptop"), "{}", o.stdout);
    // Over the LAN a limit can be lifted, but a command cannot be changed:
    // that stays on the host's own dashboard.
    let set = |body: &str| {
        https(
            port,
            &fp,
            "POST",
            "/api/demo/action",
            &format!("{cookie}X-Aiq: 1\r\nContent-Type: application/json\r\n"),
            body,
        )
    };
    let r = set(r#"{"do":"set","key":"review_diff_lines","value":"5000","for_hours":4}"#);
    assert_eq!(r.code, 200, "{}", r.body);
    let r = set(r#"{"do":"set","key":"gate","value":"sh evil.sh"}"#);
    assert!(r.body.contains("REFUSED"), "{} {}", r.code, r.body);
    // Landing without a gate is the host's too.
    let r = set(r#"{"do":"land_now","id":"APP-1-01"}"#);
    assert!(r.body.contains("REFUSED"), "{} {}", r.code, r.body);
    // The machine-wide cap is a limit too (the owner's choice, 2026-12-21).
    let r = set(r#"{"do":"machine_workers","value":"3"}"#);
    assert_eq!(r.code, 200, "{}", r.body);
    assert_eq!(t.aiq(&["workers"]).json["workers"], 3);
    // Updating aiq stays on the host.
    let r = https(
        port,
        &fp,
        "POST",
        "/api/update/upload",
        &format!("{cookie}X-Aiq: 1\r\n"),
        "x",
    );
    assert_eq!(r.code, 403, "{}", r.body);
    // A removed device is locked out at once.
    assert_eq!(t.aiq(&["remote", "remove", "laptop"]).code, 0);
    assert_eq!(get("/api/projects", &cookie).code, 401);
}
