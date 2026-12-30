//! A second PC in the scenarios: its own `AIQ_HOME` and its own clone of
//! the repository, running `aiq agent` against the test's `aiq serve --lan`.
//! Its ait reaches the host's tracker through `AIT_DB` (as a remote-mode
//! ait would on a real second PC).

use super::serve::Server;
use super::{Out, T, TIMEOUT, ait_exe, wait};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::Instant;

/// The test certificate, where `aiq serve --lan` looks for it.
pub fn lan_certs(t: &T) {
    let tls = t.dir.join("aiqhome").join("tls");
    std::fs::create_dir_all(&tls).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::copy(fixtures.join("lan-cert.pem"), tls.join("cert.pem")).unwrap();
    std::fs::copy(fixtures.join("lan-key.pem"), tls.join("key.pem")).unwrap();
}

/// Waits (at most 30 s) until `f` holds.
pub fn wait_for(f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "timed out waiting"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

pub struct Laptop<'a> {
    t: &'a T,
    pub home: PathBuf,
    clone: PathBuf,
    host: String,
    token: String,
    fingerprint: String,
}

/// A running `aiq agent` (or `aiq run`), stopped when dropped.
pub struct Running(Child);

impl Running {
    pub fn spawn(c: &mut std::process::Command) -> Running {
        Running(c.spawn().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl<'a> Laptop<'a> {
    pub fn new(t: &'a T, srv: &Server, token: &str) -> Laptop<'a> {
        let lan = &srv.first["lan"];
        let home = t.dir.join("laptophome");
        std::fs::create_dir_all(&home).unwrap();
        let clone = t.dir.join("laptop").join("demo");
        std::fs::create_dir_all(clone.parent().unwrap()).unwrap();
        let (from, to) = (
            t.repo.to_string_lossy().to_string(),
            clone.to_string_lossy().to_string(),
        );
        t.git_in(&t.dir, &["clone", "-q", &from, &to]);
        Laptop {
            t,
            home,
            clone,
            host: format!("127.0.0.1:{}", lan["port"].as_u64().unwrap()),
            token: token.to_string(),
            fingerprint: lan["fingerprint"].as_str().unwrap().to_string(),
        }
    }

    pub fn clone_dir(&self) -> &std::path::Path {
        &self.clone
    }

    fn env(&self) -> Vec<(String, String)> {
        let db = self.t.repo.join(".git").join("ait").join("tracker.db");
        vec![
            ("AIQ_HOME".into(), self.home.to_string_lossy().to_string()),
            ("AIT_DB".into(), db.to_string_lossy().to_string()),
            ("AIQ_AGENT_POLL_MS".into(), "200".into()),
            ("AIQ_MACHINE".into(), "laptop".into()),
        ]
    }

    fn args<'b>(&'b self, args: &[&'b str]) -> Vec<&'b str> {
        let mut a = args.to_vec();
        if args.first() == Some(&"agent") {
            a.extend([
                "--host",
                &self.host,
                "--token",
                &self.token,
                "--fingerprint",
                &self.fingerprint,
            ]);
        }
        a
    }

    /// `aiq <args> --json` on the laptop (`agent` gets the host's address,
    /// token and fingerprint).
    pub fn aiq(&self, args: &[&str]) -> Out {
        let env = self.env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        wait(
            self.t
                .aiq_cmd(&self.clone, &self.args(args), &env)
                .spawn()
                .unwrap(),
        )
    }

    /// Registers the clone as `project`, with the scenario's ait.
    pub fn register(&self, project: &str) {
        let c = self.clone.to_string_lossy().to_string();
        let a = ait_exe();
        let o = self.aiq(&["project", "add", &c, "--name", project, "--ait", &a]);
        assert_eq!(o.code, 0, "{}", o.stdout);
    }

    /// Starts `aiq agent` (its messages go to `<dir>/agent.err`).
    pub fn start(&self) -> Running {
        self.start_with(&[])
    }

    /// Starts `aiq agent` with more options.
    pub fn start_with(&self, more: &[&str]) -> Running {
        self.start_env(more, &[])
    }

    /// Starts `aiq agent` with more options and environment variables.
    pub fn start_env(&self, more: &[&str], vars: &[(&str, &str)]) -> Running {
        let env = self.env();
        let mut env: Vec<(&str, &str)> =
            env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        env.extend(vars);
        let err = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.t.dir.join("agent.err"))
            .unwrap();
        let child = self
            .t
            .aiq_cmd(
                &self.clone,
                &self.args(&[&["agent", "--slots", "2"], more].concat()),
                &env,
            )
            .stdout(Stdio::null())
            .stderr(Stdio::from(err))
            .spawn()
            .unwrap();
        let _ = TIMEOUT;
        Running(child)
    }
}

/// A free port whose port below is free too (the dashboard and its LAN
/// listener, as a new host takes them).
pub fn free_pair() -> u16 {
    for _ in 0..50 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        if p > 1025 && std::net::TcpListener::bind(("127.0.0.1", p - 1)).is_ok() {
            return p;
        }
    }
    panic!("no free pair of ports");
}
