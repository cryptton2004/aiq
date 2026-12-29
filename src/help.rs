//! The text of `aiq help`.

pub const HELP: &str = "aiq: merge queue for an ait-tracked repository

Usage: aiq <command> [options] [--json] [--repo <path> | --project <name>] [--config <file>]

Commands:
  install        check the config and add the gate worktree
  status [--line]
                 main, the owner's checkout, the gate worktree, the queue,
                 alarms, stalls and idle workers; --line: one line for a
                 SessionStart hook
  land <rev>     queue a commit (a fast-forward of main) and try to publish it
  tick           one pass: publish what the queue can publish, close issues
                 whose merges reached main, integrate reviewed issues (up to
                 batch_max in one gate), collect finished workers and start
                 reviews and builds
  run            a tick of every registered project every tick_seconds
                 until stopped [--interval <seconds>] [--ticks <n>]
  project add <path> [--name n] [--weight w] [--ait <ait.exe>|off]
                 | project list
                 the projects aiq serves (AIQ_HOME/projects.cfg), and the
                 ait each uses; add again to change one
  workers [<n>|off]  the machine-wide cap on workers, over every project
  approve <ID>   let an issue be planned and built, even one ait's approvals do
                 not cover (tooling work waits for it); says what happens next;
                 its protected change still needs allow
  allow <ID>     let task/<ID>'s protected-path changes land (until they change)
  regate <ID>    gate an issue a red gate sent back again, on the branch
                 it has (no rebuild): for a red that was not its fault
  gate-next <ID> [--off]
                 gate a reviewed issue before the others, alone (after the
                 gate that runs now); --off: its ordinary turn again
  land-now <ID>  land a reviewed issue at once, without its gate: only the quick
                 check (pregate) runs, and main's full run follows
  unpark <ID>    integrate again an issue parked after its green gate did not publish
  start|submit|release <ID> --as <session> [--note t]
                 work an issue by hand through aiq's own paths: claim it and
                 get its worktree and brief; submit it for review; give it back
  delegate <ID>... [--now]  queue issues for the next free workers (frame
                 or build as their state says); --now: even in peak hours or paused
  push [--remote r]
                 ait backup, ait check --git, then main to origin (ff-only)
  prohibitions   the prohibition-list comparison per arm (prohibition_trial)
  trial          the impact-list and decisions-file trials so far
  trial lead     the delegation pilot per arm (lead_trial)
  replay --policy <name> [--since 30d]  what another dispatch order would have picked
  clean-room [on|off]  workers load only the brief, rules and pack (clean.<engine>)
  boot-cost      measure each engine command's start-up tokens per role on this PC
  lint-prompts   count prohibition lines in the prompt.* files
  pause [--reason r] | resume
                 stop or restart new workers in this project (running jobs
                 finish; integration goes on)
  serve [--port n] [--lan [--lan-port n] [--bind addr]]
                 the dashboard on http://127.0.0.1:<port>/ (default 7420):
                 Bridge, Waits on me, Work, Project settings; --lan also
                 serves it to other devices over HTTPS (port + 1), each
                 signed in with its own token
  remote add <name> | remote list | remote remove <name>
                 the devices that may open the LAN dashboard (a token each)
  agent --host <addr:port> --token <t> --fingerprint <sha256:...>
        [--slots n] [--lan-port n] [--check]
                 join a host's aiq serve --lan from this PC and run the jobs
                 and gates it hands over (checks this PC first; --check
                 only prints the checks)
  machines [forget <name>]  the host and its agents: online, busy slots, gaps
  migrate --to <agent> | --cancel
                 hand the host role (aiq.db, branches, devices) to an agent
  log <job> [--digest | --tail N | --grep p]
                 a job's digest (made in code), or a bounded tail or grep
  stats [--since 7d]
                 the dashboard's numbers as JSON, per project
  price [<model> <in> <out> [<cache read> [<cache write>]]]
                 prices per million tokens, so costs show in money
  marker add <name> [--minutes n] | marker list
                 a named moment (or range) on every chart
  version        print the version
  update [--from <aiq.exe or zip>] [--check] [--rollback]
                 install the latest release (or a file), or put the last one back

Exit codes: 0 ok, 1 error, 2 usage/config, 3 not found, 4 refused,
5 busy, 6 nothing to do, 7 check failed. See docs/COMMANDS.md.";
