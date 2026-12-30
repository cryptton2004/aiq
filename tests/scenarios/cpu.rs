//! The gate gets the CPU before the workers do.

use crate::common::T;

fn read(t: &T, name: &str) -> String {
    std::fs::read_to_string(t.dir.join(name)).unwrap_or_default()
}

#[test]
fn a_worker_runs_low_with_its_cores_and_the_gate_at_normal_with_all() {
    let t = T::tenant("cpu");
    t.with_engine("workers = 1\nworker_cores = 3\nworker_env = MY_THREADS={cores}\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write cpu.txt c\nbuild commit\nbuild check test:Cpu.Works\nverify verdict pass\n",
    )
    .unwrap();
    // aiq itself started low, as a scheduled task with the default priority is.
    let cfg = t.cfg().to_string_lossy().to_string();
    let tick = || {
        let args = ["tick", "--config", &cfg];
        let mut c = t.aiq_cmd(&t.repo, &args, &[]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x4000);
        }
        crate::common::wait(crate::common::spawn(&mut c))
    };
    let a = t.ready("Cpu", "it works");
    let start = std::time::Instant::now();
    while t.issue(&a)["issue"]["state"] != "done" {
        let o = tick();
        assert!(start.elapsed().as_secs() < 30, "timed out: {}", o.stdout);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    for kind in ["build", "verify"] {
        assert_eq!(
            read(&t, &format!("engine.ctl.cpu.{kind}")),
            "lowered=1 cores=3 threads=3"
        );
    }
    let all = std::thread::available_parallelism().unwrap();
    assert_eq!(
        read(&t, "gate.ctl.cpu"),
        format!("lowered=0 cores={all} threads=-")
    );
}

#[test]
fn a_worker_variable_aiq_sets_itself_is_one_needs_you_item() {
    let t = T::tenant("cpuenv");
    t.with_engine("workers = 0\nworker_env = AIQ_ISSUE=X\n");
    let o = t.aiq_cfg(&["run", "--ticks", "1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("aiq sets AIQ_ISSUE itself"), "{needs}");
}

#[test]
fn a_dropped_variable_reaches_neither_the_worker_nor_the_gate() {
    let t = T::tenant("cpudrop");
    t.with_engine(
        "workers = 1\nworker_env = SHOP_SET=given\nworker_env_drop = shop_key, SHOP_S*\n",
    );
    std::fs::write(
        t.dir.join("engine.ctl"),
        "build write a1.txt c\nbuild commit\nbuild check test:Cpu.Works\nverify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Cpu", "it works");
    let env = [
        ("SHOP_KEY", "secret"),
        ("SHOP_NAME", "demo"),
        ("SHOP_SET", "inherited"),
    ];
    t.tick_until(&env, |_| t.issue(&a)["issue"]["state"] == "done");
    for kind in ["build", "verify"] {
        assert_eq!(
            read(&t, &format!("engine.ctl.secrets.{kind}")),
            "key=- name=demo set=given"
        );
    }
    assert_eq!(read(&t, "gate.ctl.secrets"), "key=- name=demo set=-");
}
