//! Antigravity CLI (`agy`): conversations are `<home>/conversations/<id>.db` (`<home>` =
//! `~/.gemini/antigravity-cli`). agy ignores `--conversation` with an id it does not have, so
//! cryopod cannot name a new conversation itself. Each agy process writes its own log,
//! `<home>/log/cli-<time>.log` (or `--log-file`), whose first line names the process
//! ("Starting language server process with pid N") and which says "Streaming conversation <id>"
//! for each conversation it opens. The pod's conversation is the one its own process's log
//! streams; two refuse (a `/resume` inside agy). A conversation exists only after the first
//! prompt, so before that there is nothing to find. `<home>/history.jsonl` has one line per
//! prompt, which gives the title (the first prompt) and the last activity.
//! An agy attached to a shared server (`agy server start`) logs no language server of its own,
//! so it is never found and never frozen: its memory is in the server.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use super::{
    born_after, clean_path, from_unix_ms, has_flag, is_uuid, list, named, null_as_default, only,
    Agent, Base, FindError, Info, Named, PodView,
};
use crate::help::{self, Positionals};

/// The flags of agy 1.5.32 (`agy --help`), written as a help text cryopod can parse: Go's flag
/// list shows no value names, so the value flags get one here. `-p`/`--print` take the prompt.
const FLAGS: &str = "Options:
  --add-dir <dir>
  --agent <name>
  -c, --continue
  -r, --conversation <id>
  --resume <id>
  --dangerously-skip-permissions
  --disable-slash-commands
  --effort <level>
  --hub
  --hub-port <port>
  -i, --prompt-interactive <prompt>
  --input-format <format>
  --json-schema <schema>
  --log-file <path>
  --mode <mode>
  --model <model>
  --new-project
  --no-server
  --output-format <format>
  -p, --print <prompt>
  --prompt <prompt>
  --print-timeout <duration>
  --project <project>
  --remote-agent
  --remote-control
  --sandbox
  --server
  --settings <json>

Commands:
  acp
  agent
  agents
  agentview
  changelog
  conversations
  help
  install
  login
  logout
  mcp
  mic-serve
  models
  plugin
  plugins
  remote-control
  server
  update
  usage
";

const ID: [&str; 3] = ["-r", "--conversation", "--resume"];
/// Every flag that picks the conversation.
const ANY: [&str; 5] = ["-r", "--conversation", "--resume", "-c", "--continue"];

pub(super) struct Agy(pub(super) Base);

impl Agy {
    pub(super) fn new(bin: &Path, state_dir: &Path) -> Agy {
        let mut b = Base::new("agy", bin, state_dir);
        b.drop = HashSet::from([
            "-r",
            "--conversation",
            "--resume",
            "-c",
            "--continue",
            // the first prompt: never send it twice
            "-i",
            "--prompt-interactive",
            // a resume opens the conversation's own project
            "--new-project",
        ]);
        b.oneshot.extend([
            "-p", "--print", "--prompt",
            // the web UI or a shared server hold the chat, not this process
            "--hub", "--server",
        ]);
        b.home_dir = Some(".gemini/antigravity-cli");
        b.load = Box::new(|_| help::parse(FLAGS, "agy"));
        Agy(b)
    }
}

/// The log this pod's agy writes: `--log-file`, else the one under `<home>/log` whose first
/// line names one of the pod's processes. `Ok(None)`: none (not started yet, or attached to a
/// shared server); two refuse.
fn log_of(home: &Path, pod: &PodView) -> Result<Option<PathBuf>, FindError> {
    match named(&pod.args, &["--log-file"]) {
        Named::Absent => {}
        // a `~` the shell left unexpanded: agy's own reading of it is unknown
        Named::Id(p) if p.starts_with('~') => return Ok(None),
        Named::Id(p) => return Ok(Some(clean_path(&Path::new(&pod.cwd).join(p)))),
        Named::Unnamed => return Ok(None),
    }
    let floor = born_after(pod.started);
    let pids: HashSet<i32> = pod.pids().collect();
    let mine: Vec<PathBuf> = list(&home.join("log"), |n| {
        n.starts_with("cli-") && Path::new(n).extension().is_some_and(|e| e == "log")
    })
    .into_iter()
    // a log still written to since the pod started; older ones are other runs'
    .filter(|f| modified(f).is_some_and(|t| t >= floor))
    .filter(|f| log_pid(f).is_some_and(|p| pids.contains(&p)))
    .collect();
    if mine.len() > 1 {
        return Err(FindError::Ambiguous(format!(
            "{} agy logs name this pod's processes; cryopod will not guess which one is open",
            mine.len()
        )));
    }
    Ok(mine.into_iter().next())
}

fn modified(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The pid in the log's "Starting language server process with pid N" line, which agy writes
/// first; only the first lines are read.
fn log_pid(log: &Path) -> Option<i32> {
    let f = fs::File::open(log).ok()?;
    BufReader::new(f.take(8192))
        .lines()
        .map_while(Result::ok)
        .take(5)
        .find_map(|l| pid_in(&l))
}

/// The pid at the end of a "Starting language server process with pid N" line.
fn pid_in(line: &str) -> Option<i32> {
    let (_, rest) = line.split_once("Starting language server process with pid ")?;
    rest.trim().parse().ok()
}

/// Every conversation id after "Streaming conversation " in `text`, in order.
fn streamed(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_once("Streaming conversation ").map(|(_, r)| r))
        .filter_map(|r| r.get(..36))
        .filter(|id| is_uuid(id))
        .map(str::to_owned)
        .collect()
}

/// One line of `history.jsonl`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Prompt {
    #[serde(deserialize_with = "null_as_default")]
    display: String,
    #[serde(deserialize_with = "null_as_default")]
    timestamp: i64,
    #[serde(rename = "conversationId")]
    #[serde(deserialize_with = "null_as_default")]
    conversation_id: String,
}

/// The first prompt of conversation `sid` (its title) and the time of its last prompt.
fn history(home: &Path, sid: &str) -> (String, Option<SystemTime>) {
    let Ok(f) = fs::File::open(home.join("history.jsonl")) else {
        return (String::new(), None);
    };
    let mut title = String::new();
    let mut last = None;
    for p in BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter(|l| l.contains(sid))
        .filter_map(|l| serde_json::from_str::<Prompt>(&l).ok())
        .filter(|p| p.conversation_id == sid)
    {
        if title.is_empty() {
            p.display
                .lines()
                .next()
                .unwrap_or_default()
                .clone_into(&mut title);
        }
        last = Some(from_unix_ms(p.timestamp));
    }
    (title, last)
}

impl Agent for Agy {
    fn base(&self) -> &Base {
        &self.0
    }

    /// `--conversation`, `-r` and `--resume` name a conversation by id.
    fn recorded_id(&self, args: &[String]) -> Option<String> {
        if has_flag(args, &["-c", "--continue"]) {
            return None;
        }
        match named(args, &ID) {
            Named::Id(id) if is_uuid(id) => Some(id.to_owned()),
            _ => None,
        }
    }

    fn resumes_unnamed(&self, args: &[String]) -> bool {
        has_flag(args, &ANY) && self.recorded_id(args).is_none()
    }

    fn find(&self, pod: &PodView) -> Result<Option<Info>, FindError> {
        // conversations run elsewhere
        if has_flag(&pod.args, &["--remote-agent"]) {
            return Ok(None);
        }
        if pod.unknown_resume {
            return Err(FindError::Ambiguous(
                "this pod resumed an agy conversation without its id (like -c), so cryopod cannot tell which one it is; start it with --conversation <id> to freeze it".into(),
            ));
        }
        let Some(home) = self.0.home_of(pod) else {
            return Ok(None);
        };
        let Some(log) = log_of(&home, pod)? else {
            return Ok(None);
        };
        let Ok(text) = fs::read(&log) else {
            return Ok(None);
        };
        let Some(sid) = only(streamed(&String::from_utf8_lossy(&text)), "agy")? else {
            // no prompt yet: agy has made no conversation
            return Ok(None);
        };
        let recorded = pod.recorded_id();
        if !recorded.is_empty() && recorded != sid {
            return Err(FindError::Ambiguous(format!(
                "this pod resumed agy conversation {recorded} but now shows {sid}; cryopod will not guess which one is open"
            )));
        }
        let db = home.join("conversations").join(format!("{sid}.db"));
        if !db.exists() {
            return Ok(None);
        }
        let (title, last_prompt) = history(&home, &sid);
        let written = [db.with_extension("db-wal"), db]
            .iter()
            .filter_map(|p| modified(p))
            .max();
        Ok(Some(Info {
            sid,
            title,
            active: written.max(last_prompt),
            ..Info::default()
        }))
    }

    fn resume_argv(&self, name: &str, args: &[String], info: &Info) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        out.extend(self.0.clean(args, &HashSet::new(), Positionals::Drop));
        out.extend(["--conversation".to_owned(), info.sid.clone()]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(home: &Path, child: i32, args: &[&str]) -> PodView {
        PodView {
            child,
            child_tree: Vec::new(),
            cwd: "/w".into(),
            started: SystemTime::now() - std::time::Duration::from_secs(60),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            recorded: None,
            home: Some(home.to_path_buf()),
            rivals: Vec::new(),
            unknown_resume: false,
            prompt_since: None,
        }
    }

    const A: &str = "62a24c48-36d8-4778-851c-54b6a2ca3fd2";
    const B: &str = "0e9c29fb-8791-4bb6-b76d-1ce881d098ff";

    #[test]
    fn finds_the_conversation_its_own_process_streams() {
        let tmp = crate::testutil::TempDir::new();
        let home = tmp.path();
        fs::create_dir_all(home.join("log")).expect("log dir");
        fs::create_dir_all(home.join("conversations")).expect("conv dir");
        let pid_line = |p: i32| {
            format!("I1217 server.go:3675] Starting language server process with pid {p}\n")
        };
        let stream =
            |id: &str| format!("I1217 conversation_manager.go:1950] Streaming conversation {id}\n");
        // another process's log streams B; ours streams A
        fs::write(
            home.join("log/cli-1.log"),
            format!("{}{}", pid_line(111), stream(B)),
        )
        .expect("w");
        fs::write(
            home.join("log/cli-2.log"),
            format!("{}{}", pid_line(222), stream(A)),
        )
        .expect("w");
        fs::write(home.join(format!("conversations/{A}.db")), "").expect("w");
        fs::write(
            home.join("history.jsonl"),
            format!(
                "{{\"display\":\"fix the build\\nplease\",\"timestamp\":1797552211147,\"conversationId\":\"{A}\"}}\n{{\"display\":\"other\",\"timestamp\":1,\"conversationId\":\"{B}\"}}\n{{\"display\":\"go\",\"timestamp\":1797589180513,\"conversationId\":\"{A}\"}}\n"
            ),
        )
        .expect("w");
        let agy = Agy::new(Path::new("agy"), home);
        let info = agy.find(&pod(home, 222, &[])).expect("find").expect("some");
        assert_eq!(info.sid, A, "the pod's own log");
        assert_eq!(info.title, "fix the build", "first prompt, first line");
        assert_eq!(
            agy.resume_argv(
                "agy",
                &["--model".into(), "m".into(), "-i".into(), "hi".into()],
                &info
            ),
            vec!["agy", "--model", "m", "--conversation", A],
            "resume drops the first prompt"
        );
        // no log names the pod: nothing to freeze
        assert!(
            agy.find(&pod(home, 333, &[])).expect("find").is_none(),
            "unknown pid"
        );
        // a resumed id that differs from the streamed one refuses
        let mut p = pod(home, 222, &["--conversation", B]);
        p.recorded = agy.recorded_id(&p.args);
        assert!(agy.find(&p).is_err(), "recorded B, streaming A");
        // two conversations in one process refuse
        fs::write(
            home.join("log/cli-2.log"),
            format!("{}{}{}", pid_line(222), stream(A), stream(B)),
        )
        .expect("w");
        assert!(agy.find(&pod(home, 222, &[])).is_err(), "two conversations");
    }

    #[test]
    fn continue_names_no_conversation() {
        let agy = Agy::new(Path::new("agy"), Path::new(""));
        let s = |v: &[&str]| v.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert_eq!(agy.recorded_id(&s(&["-r", A])).as_deref(), Some(A), "-r id");
        assert!(agy.resumes_unnamed(&s(&["-c"])), "-c");
        assert!(
            agy.resumes_unnamed(&s(&["--conversation", "latest"])),
            "not an id"
        );
        assert!(!agy.interactive(&s(&["-p", "hi"])), "print mode");
        assert!(
            !agy.interactive(&s(&["conversations", "list"])),
            "subcommand"
        );
        assert!(
            agy.interactive(&s(&["--model", "conversations"])),
            "a value, not a subcommand"
        );
    }

    #[test]
    fn reads_the_pid_line() {
        assert_eq!(
            pid_in("I1217 17:30:05.026829      66 server.go:3675] Starting language server process with pid 4966"),
            Some(4966),
            "pid"
        );
        assert_eq!(
            pid_in("I1217 server.go:1591] Setting GOMAXPROCS to 4"),
            None,
            "other line"
        );
    }

    #[test]
    fn lists_streamed_conversations_in_order() {
        let log = "I1217 server.go:1502] Created conversation 62a24c48-36d8-4778-851c-54b6a2ca3fd2 (backend=X)
I1217 conversation_manager.go:1950] Streaming conversation 62a24c48-36d8-4778-851c-54b6a2ca3fd2
I1217 manager.go:1434] Full redraw completed for conversation 0e9c29fb-8791-4bb6-b76d-1ce881d098ff
I1218 conversation_manager.go:1950] Streaming conversation 0e9c29fb-8791-4bb6-b76d-1ce881d098ff
I1218 conversation_manager.go:1950] Streaming conversation not-a-uuid
";
        assert_eq!(
            streamed(log),
            vec![
                "62a24c48-36d8-4778-851c-54b6a2ca3fd2".to_owned(),
                "0e9c29fb-8791-4bb6-b76d-1ce881d098ff".to_owned()
            ],
            "only Streaming lines with a uuid"
        );
    }
}
