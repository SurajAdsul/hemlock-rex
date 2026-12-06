//! A pane's foreground job as `ps` shows it: every process in one process
//! group, with its parent, executable and command line. Rex's `process`
//! names the job's leader and its ancestors; what else runs in the job, and
//! the arguments a shell was started with, come from here.

use crate::agent::clis::App;
use std::collections::HashMap;
use std::process::Command;

/// The processes in the process group `leader` leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub leader: u32,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub pid: u32,
    pub ppid: u32,
    /// The executable's file name, as the kernel recorded it at exec, the
    /// way Rex names a process: `bash` for a bash started as `claude`.
    pub name: String,
    /// Its command line split at spaces, as `ps` joins the arguments with
    /// them: argv0 first. A path with a space in it splits too, which can
    /// only make a process unrecognised, never recognised as another.
    pub words: Vec<String>,
}

/// Languages whose process names the script it runs, not the program.
const INTERPRETERS: &[&str] = &["node", "nodejs", "bun", "deno", "ruby", "perl"];

impl Job {
    /// The jobs `leaders` lead, from one `ps` run. A pid that leads no
    /// process group, or whose `ps` failed, has no entry; a process that
    /// exited before its name was read is left out.
    pub fn read(leaders: &[u32]) -> HashMap<u32, Job> {
        if leaders.is_empty() {
            return HashMap::new();
        }
        let mut ps = Command::new("ps");
        ps.args(["-o", "pid=,ppid=,pgid=,args="]);
        // With COMMAND_MODE=legacy, macOS `ps -g` takes no argument and
        // lists only group leaders, so a busy job would look like its
        // leader alone.
        ps.env_remove("COMMAND_MODE");
        // macOS selects by process group; elsewhere `-g` means something
        // else, so list everything and keep the groups asked for.
        if cfg!(target_os = "macos") {
            let list: Vec<String> = leaders.iter().map(u32::to_string).collect();
            ps.args(["-g", &list.join(",")]);
        } else {
            ps.arg("-A");
        }
        // ps exits with 1 when a group has no process; it still prints the
        // others.
        let out = ps
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        parse(&out, leaders, exe_name)
    }

    pub fn leader_process(&self) -> Option<&Member> {
        self.members.iter().find(|m| m.pid == self.leader)
    }

    /// The leader runs with nothing else in its job.
    pub fn alone(&self) -> bool {
        self.members.len() == 1 && self.leader_process().is_some()
    }

    /// The members other than the leader that it started, or that one it
    /// started did. A process left behind by one that exited belongs to
    /// launchd (or init) now, outside the job, so it isn't one.
    pub fn started_by_leader(&self) -> Vec<&Member> {
        let parent: HashMap<u32, u32> = self.members.iter().map(|m| (m.pid, m.ppid)).collect();
        let descends = |mut pid: u32| {
            for _ in 0..self.members.len() {
                match parent.get(&pid) {
                    Some(&ppid) if ppid == self.leader => return true,
                    Some(&ppid) => pid = ppid,
                    None => return false,
                }
            }
            false
        };
        self.members
            .iter()
            .filter(|m| m.pid != self.leader && descends(m.pid))
            .collect()
    }
}

impl Member {
    pub fn argv0(&self) -> &str {
        self.words.first().map_or("", String::as_str)
    }

    /// Its arguments after argv0.
    pub fn args(&self) -> &[String] {
        self.words.get(1..).unwrap_or_default()
    }

    /// For an interpreter, the script it runs: its first argument that
    /// isn't an option, unless it runs code given on the command line.
    pub fn script(&self) -> Option<&str> {
        let program = App::stem(self.argv0());
        if !(INTERPRETERS.contains(&program.as_str()) || program.starts_with("python")) {
            return None;
        }
        self.args()
            .iter()
            .take_while(|a| !matches!(a.as_str(), "-c" | "-e" | "-m" | "-p" | "--eval" | "--print"))
            .find(|a| !a.starts_with('-'))
            .map(String::as_str)
    }

    /// The program, as agent detection names it: a shell's executable is a
    /// shell whatever its argv0.
    pub fn app(&self) -> App {
        App::from_process(self.script(), Some(self.argv0()), Some(&self.name))
    }

    /// Started with no command or script to run: only flags that choose a
    /// login or interactive shell and which startup files it reads. Anything
    /// else, such as `-c`, `-s` or a script, gives a shell something to run
    /// in place of its prompt.
    pub fn interactive(&self) -> bool {
        self.args().iter().all(|arg| {
            INTERACTIVE_FLAGS.contains(&arg.as_str())
                || arg.strip_prefix('-').is_some_and(|flags| {
                    !flags.is_empty() && flags.chars().all(|c| "ilfd".contains(c))
                })
        })
    }
}

const INTERACTIVE_FLAGS: &[&str] = &[
    "--login",
    "--interactive",
    "--norc",
    "--noprofile",
    "--no-rcs",
    "--no-globalrcs",
    "--no-config",
];

/// The executable's name for `pid`, as Rex reads it; `None` once it exited.
#[cfg(target_os = "macos")]
fn exe_name(pid: u32) -> Option<String> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut buf = [0u8; 256];
    // SAFETY: proc_name writes at most 256 bytes, `buf`'s size, into `buf`
    // and returns how many it wrote, or 0 on failure.
    let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), 256) };
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    Some(String::from_utf8_lossy(&buf[..len]).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn exe_name(pid: u32) -> Option<String> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(comm.trim_end().to_owned())
}

/// `name` gives each process's executable name.
fn parse(out: &str, leaders: &[u32], name: impl Fn(u32) -> Option<String>) -> HashMap<u32, Job> {
    let mut jobs: HashMap<u32, Job> = HashMap::new();
    for line in out.lines() {
        let mut words = line.split_whitespace();
        let mut number = || words.next().and_then(|w| w.parse::<u32>().ok());
        let (Some(pid), Some(ppid), Some(pgid)) = (number(), number(), number()) else {
            continue;
        };
        if !leaders.contains(&pgid) {
            continue;
        }
        let Some(name) = name(pid) else {
            continue;
        };
        jobs.entry(pgid)
            .or_insert_with(|| Job {
                leader: pgid,
                members: vec![],
            })
            .members
            .push(Member {
                pid,
                ppid,
                name,
                words: words.map(str::to_owned).collect(),
            });
    }
    jobs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::clis;

    const PS: &str = "\
  100     1   100 -zsh
  200   100   200 bash -c /usr/bin/python3 /opt/agents/claude claude-code; exec bash -i
  201   200   200 /opt/homebrew/Cellar/python@3.13/3.13.11/Frameworks/Python.framework/Versions/3.13/Resources/Python.app/Contents/MacOS/Python /opt/agents/claude claude-code
  202   201   200 sleep 600
  203     1   200 sleep 601
  300   100   300 node --no-warnings /opt/homebrew/bin/codex
  301   300   300 /opt/lib/codex/bin/codex-aarch64
  204   200   200 sleep 602
  400   100   400 claude
  999     1   999 not asked for
";

    /// The executable names: 204 exited before its name was read, 400 is a
    /// bash started as `claude`.
    fn name(pid: u32) -> Option<String> {
        let name = match pid {
            100 => "zsh",
            200 | 400 => "bash",
            201 => "Python",
            202 | 203 => "sleep",
            300 => "node",
            301 => "codex-aarch64",
            999 => "x",
            _ => return None,
        };
        Some(name.to_owned())
    }

    #[test]
    fn reads_each_group_asked_for_with_its_members() {
        let jobs = parse(PS, &[100, 200, 300, 500], name);
        assert_eq!(jobs.len(), 3);
        assert!(jobs[&100].alone());
        assert_eq!(jobs[&200].members.len(), 4);
        assert!(!jobs[&200].alone());
        assert_eq!(
            jobs[&200].leader_process().unwrap().args(),
            [
                "-c",
                "/usr/bin/python3",
                "/opt/agents/claude",
                "claude-code;",
                "exec",
                "bash",
                "-i"
            ]
        );
        assert!(!jobs.contains_key(&500) && !jobs.contains_key(&999));
    }

    #[test]
    fn a_process_left_behind_by_one_that_exited_isnt_started_by_the_leader() {
        let jobs = parse(PS, &[200], name);
        let started: Vec<u32> = jobs[&200]
            .started_by_leader()
            .iter()
            .map(|m| m.pid)
            .collect();
        assert_eq!(started, [201, 202], "203's parent is launchd");
    }

    #[test]
    fn names_a_shell_by_its_executable_an_interpreter_by_its_script_else_by_argv0() {
        let jobs = parse(PS, &[200, 300, 400], name);
        let app = |pid: u32| {
            jobs.values()
                .flat_map(|j| &j.members)
                .find(|m| m.pid == pid)
                .unwrap()
                .app()
        };
        let agent = |name| App::Agent(clis::named(name).unwrap());
        assert_eq!(app(200), App::Shell, "a shell is never named by its script");
        assert_eq!(app(201), agent("claude"));
        assert_eq!(app(202), App::Other("sleep".into()));
        assert_eq!(app(300), agent("codex"));
        assert_eq!(app(301), App::Other("codex-aarch64".into()));
        assert_eq!(app(400), App::Shell, "a shell whatever its argv0");
        let inline = Member {
            pid: 1,
            ppid: 0,
            name: "python3".into(),
            words: ["python3", "-c", "import pty; pty.spawn(['zsh'])"]
                .map(str::to_owned)
                .into(),
        };
        assert_eq!(inline.script(), None);
    }

    #[test]
    fn reads_a_live_process_group() {
        use std::os::unix::process::CommandExt;
        let leader = |script: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let mut wrapper = leader("sleep 5; true");
        let mut alone = leader("exec sleep 5");
        let ids = [wrapper.id(), alone.id()];
        let started = |jobs: &HashMap<u32, Job>| -> Vec<String> {
            jobs.get(&ids[0]).map_or_else(Vec::new, |job| {
                job.started_by_leader()
                    .iter()
                    .map(|m| m.argv0().to_owned())
                    .collect()
            })
        };
        // sh forks before the child execs sleep, and ps names a child
        // caught between the two `(bash)`, so wait for the exec.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut jobs = Job::read(&ids);
        while started(&jobs) != ["sleep"] && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            jobs = Job::read(&ids);
        }
        assert_eq!(started(&jobs), ["sleep"], "sh waits on sleep");
        assert!(jobs[&ids[1]].alone(), "sleep alone in its job");
        for child in [&mut wrapper, &mut alone] {
            let group = -i32::try_from(child.id()).unwrap();
            // SAFETY: kill(2) with a negative pid signals that process group.
            unsafe { libc::kill(group, libc::SIGKILL) };
            child.wait().unwrap();
        }
    }
}
