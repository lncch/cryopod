//! The pod's state and its one owner thread: every input arrives as an [`Event`] on one channel.

use std::collections::HashSet;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::proxy::{self, Proc, Sinks};
use super::safety::{self, Force, UserPin};
use super::screen::{self, Chat, CLEAR, FOCUS_IN, FOCUS_OUT};
use super::unsent::{split_replies, Unsent};
use super::win32_input::to_legacy;
use crate::agents::{self, Agent, FindError, Info, PodView};
use crate::config::Config;
use crate::procs::{self, Table};
use crate::state::{self, Pod, Reply, Request};
use crate::sys::{self, SIGHUP, SIGTERM, SIGWINCH};

/// What list judges by when auto-freeze is off.
const DEFAULT_MIN_IDLE: Duration = Duration::from_mins(20);
/// After a thaw, queued keys go out once the agent's output has been quiet this long...
const READY_QUIET: Duration = Duration::from_millis(300);
/// ...or after this long at most.
const READY_MAX: Duration = Duration::from_secs(5);
/// How often a thawing pod checks whether the agent is ready.
const WAKE_POLL: Duration = Duration::from_millis(50);
/// An agent that fails this soon after a thaw failed to resume: the pod stays frozen.
const THAW_FAIL_WINDOW: Duration = Duration::from_secs(10);
/// q closes the frozen pod only if nothing follows it this soon.
const Q_QUIET: Duration = Duration::from_millis(300);
/// After a hangup is forwarded, how long the agent gets to exit.
const HANGUP_WAIT: Duration = Duration::from_secs(10);
/// With auto-freeze off, ticks only refresh what list shows, this often.
const LIST_REFRESH: Duration = Duration::from_mins(5);

/// Everything the owner thread reacts to.
#[derive(Debug)]
pub(super) enum Event {
    /// One stdin read and when it arrived.
    Input(Vec<u8>, Instant),
    /// The terminal is gone.
    InputClosed,
    /// The agent run of this generation exited.
    Exited(u64),
    Signal(i32),
    Tick,
    Facts(Facts),
    Control(Request, Sender<Reply>),
    /// A check or freeze request with the facts gathered for it off the loop.
    ControlFacts(Request, Sender<Reply>, Facts),
}

/// What the safety checks read from outside the pod.
#[derive(Debug)]
pub(super) struct Facts {
    /// The agent run it describes.
    generation: u64,
    /// The gather's number: one started earlier can finish later, and is then stale.
    seq: u64,
    /// `Err`: the process table could not be read.
    found: io::Result<(Table, Result<Option<Info>, FindError>)>,
}

/// Touches no loop state, so it can run on any thread.
fn gather(
    agent: &dyn Agent,
    p: &Pod,
    (generation, seq): (u64, u64),
    prompt_since: Option<SystemTime>,
) -> Facts {
    let found = procs::snapshot_for_pod(&agents::names()).map(|t| {
        let view = PodView {
            child: p.child,
            child_tree: t.descendants(p.child),
            cwd: p.cwd.clone(),
            started: p.started.map_or(UNIX_EPOCH, SystemTime::from),
            args: p.args.clone(),
            recorded: agent.recorded_id(&p.args),
            home: (!p.home.is_empty()).then(|| PathBuf::from(&p.home)),
            rivals: agents::rivals(
                &state::list().unwrap_or_default(),
                agent.name(),
                &p.cwd,
                p.id,
            ),
            unknown_resume: agent.resumes_unnamed(&p.args),
            prompt_since,
        };
        let info = agent.find(&view);
        (t, info)
    });
    Facts {
        generation,
        seq,
        found,
    }
}

/// A freeze whose SIGTERM outlived the wait: if the agent exits within 2 x the wait and the user
/// sent it nothing meanwhile, the freeze finishes.
#[derive(Debug)]
struct Pending {
    info: Info,
    mb: i64,
    /// When the SIGTERM was sent.
    at: Instant,
}

/// Fixed for the pod's life.
#[derive(Debug)]
pub(super) struct Settings {
    pub(super) name: String,
    pub(super) bin: PathBuf,
    pub(super) cfg: Config,
    /// A shell under the agent older than this may run a background command.
    pub(super) bg_min: Duration,
    /// How long a freeze waits for the agent after its SIGTERM.
    pub(super) term_wait: Duration,
    pub(super) tick: Duration,
    /// Test hook: panic on the first key.
    pub(super) test_panic: bool,
    /// Test hook: each background check waits this long first (a slow session store).
    pub(super) test_gather_delay: Duration,
    /// Test hook: a further delay for the gathers of check and freeze requests only.
    pub(super) test_control_gather_delay: Duration,
}

/// All pod state. Only the thread running [`Loop::run`] touches it.
pub(super) struct Loop {
    agent: Arc<dyn Agent>,
    set: Settings,
    p: Pod,
    sinks: Sinks,
    /// `None` while frozen.
    cur: Option<Proc>,
    generation: u64,
    unsent: Unsent,
    last_key: Option<SystemTime>,
    /// The first key of this agent run (reset on every start).
    first_key: Option<SystemTime>,
    /// `first_key` once the input may have sent a prompt (reset on every start); `None`
    /// before: no new session can be this run's.
    prompt_since: Option<SystemTime>,
    schedule_pending: bool,
    /// After a thaw, keys wait in `queue` until the agent is ready.
    waking: bool,
    queue: Vec<u8>,
    thaw_at: SystemTime,
    /// The pod as it was frozen before the last thaw: a failed resume freezes back to it.
    thawed_from: Option<Pod>,
    /// When the frozen screen was drawn; a q typed before it is a wake key.
    drawn_at: Option<Instant>,
    /// What the frozen screen says of the chat. When the agent deleted it, keys typed before
    /// the screen was drawn were meant for that chat, so they do not open a new one.
    chat: Chat,
    /// A lone q (or Q) and when it arrived: it closes the pod unless keys follow within [`Q_QUIET`].
    q: Option<(Instant, u8)>,
    pending: Option<Pending>,
    /// Gathers (tick, check and freeze) not answered yet. Checks read ps and the session store
    /// off the loop, so keys never wait on them. Ticks wait for all of them: a tick's gather
    /// started later can finish first and would make a freeze's facts stale.
    gathering: usize,
    /// Gathers started so far; each gets the next number.
    gathers: u64,
    /// The newest gather whose facts were acted on.
    applied: u64,
    last_gather: Option<Instant>,
}

impl std::fmt::Debug for Loop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loop")
            .field("pod", &self.p)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

fn closing() -> Reply {
    Reply {
        error: "the pod is closing".into(),
        ..Reply::default()
    }
}

/// Go's `time.Duration(f * float64(time.Second))`, saturating; negative or NaN is zero.
fn secs(f: f64) -> Duration {
    Duration::try_from_secs_f64(f).unwrap_or(if f > 0.0 {
        Duration::MAX
    } else {
        Duration::ZERO
    })
}

impl Loop {
    pub(super) fn new(agent: Arc<dyn Agent>, set: Settings, p: Pod, sinks: Sinks) -> Loop {
        Loop {
            agent,
            set,
            p,
            sinks,
            cur: None,
            generation: 0,
            unsent: Unsent::new(),
            last_key: None,
            first_key: None,
            prompt_since: None,
            schedule_pending: false,
            waking: false,
            queue: Vec::new(),
            thaw_at: UNIX_EPOCH,
            thawed_from: None,
            chat: Chat::Saved,
            drawn_at: None,
            q: None,
            pending: None,
            gathering: 0,
            gathers: 0,
            applied: 0,
            last_gather: None,
        }
    }

    /// Starts the agent and runs until it ends or the user quits; returns the exit code.
    pub(super) fn run(mut self, args: &[String], events: &Receiver<Event>) -> i32 {
        // A file under our pid is a dead pod's; its recorded socket must not steer serve.
        state::remove(self.p.id);
        let tx = self.sinks.events.clone();
        // Bound before the agent starts and the pod file appears, so a command sent at once
        // finds it; requests wait in the channel until the loop runs. Without a socket the pod
        // still works and auto-freezes; only outside commands fail.
        let server = state::serve(self.p.id, move |req| {
            let (reply, answer) = std::sync::mpsc::channel();
            if tx.send(Event::Control(req, reply)).is_err() {
                return closing();
            }
            // The loop drops the request unanswered when it ends.
            answer.recv().unwrap_or_else(|_| closing())
        })
        .ok();
        // Only the first start: a thaw starts from the resume command, which names the session.
        let first = self
            .agent
            .preset_session(args)
            .unwrap_or_else(|| args.to_vec());
        if let Err(e) = self.start(&first, &[]) {
            eprint!("cryopod: start {}: {e}\r\n", self.set.name);
            // no agent runs, so Go's deferred focusOff fired here too
            if self.set.cfg.wake_on_focus {
                self.sinks.screen.focus_off();
            }
            if let Some(s) = server {
                s.stop();
            }
            return 1;
        }
        let (tx, tick) = (self.sinks.events.clone(), self.set.tick);
        // Like Go's ticker: the first tick comes one period after the start.
        thread::spawn(move || loop {
            thread::sleep(tick);
            if tx.send(Event::Tick).is_err() {
                break;
            }
        });
        let code = self.event_loop(events);
        // q or a signal while frozen: the shell must not get focus reports.
        if self.cur.is_none() && self.set.cfg.wake_on_focus {
            self.sinks.screen.focus_off();
        }
        if let Some(s) = server {
            s.stop();
        }
        code
    }

    fn event_loop(&mut self, events: &Receiver<Event>) -> i32 {
        loop {
            let now = Instant::now();
            let deadline = match (self.q, self.waking) {
                (Some((at, _)), _) => Some(at + Q_QUIET),
                (None, true) => Some(now + WAKE_POLL),
                (None, false) => None,
            };
            // a freeze that waits for the agent lapses on time, so held keys go out then
            let lapse = self
                .pending
                .as_ref()
                .filter(|_| !self.agent_gone())
                .map(|p| p.at + 2 * self.set.term_wait);
            let deadline = match (deadline, lapse) {
                (Some(d), Some(l)) => Some(d.min(l)),
                (d, l) => d.or(l),
            };
            let event = match deadline {
                Some(d) => match events.recv_timeout(d.saturating_duration_since(now)) {
                    Ok(e) => Some(e),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return 1,
                },
                None => match events.recv() {
                    Ok(e) => Some(e),
                    Err(_) => return 1,
                },
            };
            let Some(event) = event else {
                if self.q.is_some_and(|(at, _)| at.elapsed() >= Q_QUIET) {
                    self.sinks.screen.print(&format!(
                        "\r\n   Left closed. To open it later:\r\n     {}\r\n\r\n",
                        screen::shell_quote(&self.p.resume)
                    ));
                    return 0;
                }
                if self.waking {
                    self.deliver_when_ready();
                }
                self.freeze_pending();
                continue;
            };
            match event {
                Event::Input(b, at) => {
                    assert!(!self.set.test_panic, "CRYOPOD_TEST_PANIC is set");
                    self.key(b, at);
                }
                Event::InputClosed => return self.hangup(SIGHUP),
                Event::Exited(generation) => {
                    if self.cur.as_ref().map(|c| c.generation) != Some(generation) {
                        continue; // a run that already ended (a freeze waited for it)
                    }
                    // Not freeze_pending(): at the lapse it would send held keys to the
                    // agent that just exited. The keys were held, so the freeze still holds.
                    if let Some(p) = self.pending.take() {
                        self.finish_slow_freeze(p);
                        continue;
                    }
                    if self.resume_failed() {
                        continue;
                    }
                    return self.agent_exited();
                }
                Event::Signal(SIGWINCH) => {
                    if let Some(c) = &self.cur {
                        c.resize();
                    }
                }
                Event::Signal(sig @ (SIGHUP | SIGTERM)) => return self.hangup(sig),
                // SIGINT, SIGQUIT: ignored, so the terminal is never left raw.
                Event::Signal(_) => {}
                Event::Tick => self.tick(),
                Event::Facts(f) => {
                    self.gathering = self.gathering.saturating_sub(1);
                    self.tick_facts(&f);
                    drop(f);
                    sys::release_free_memory(); // the process table's pages
                }
                Event::Control(req, reply) => {
                    if req.op == "close" {
                        if let Some(code) = self.handle_close(&req, &reply) {
                            return code;
                        }
                    } else if matches!(req.op.as_str(), "check" | "freeze") && self.cur.is_some() {
                        self.gather_in_background(Some((req, reply)));
                    } else {
                        let _ = reply.send(self.control(&req));
                    }
                }
                Event::ControlFacts(req, reply, f) => {
                    self.gathering = self.gathering.saturating_sub(1);
                    let _ = reply.send(self.control_with_facts(&req, &f));
                    drop(f);
                    sys::release_free_memory(); // the process table's pages
                }
            }
            // Also after events: held keys or a scroll arriving faster than WAKE_POLL would
            // otherwise keep the queued keys back as long as they continue.
            if self.waking {
                self.deliver_when_ready();
            }
        }
    }

    fn save(&self) {
        let _ = state::save(&self.p);
    }

    fn start(&mut self, args: &[String], env: &[(&str, &str)]) -> io::Result<()> {
        self.generation += 1;
        let p = proxy::start(
            &self.set.bin,
            &self.set.name,
            args,
            env,
            Path::new(&self.p.cwd),
            self.generation,
            &self.sinks,
        )?;
        self.p.state = "awake".into();
        self.p.child = p.pid;
        self.p.started = Some(screen::local(SystemTime::now()));
        self.p.args = args.to_vec();
        self.first_key = None;
        self.prompt_since = None;
        self.p.sid.clear();
        self.p.frozen_at = None;
        self.p.idle_since = None;
        self.p.resume.clear();
        self.p.why_awake.clear();
        self.p.mb = 0;
        self.cur = Some(p);
        self.pending = None;
        self.save();
        Ok(())
    }

    /// Handles one stdin chunk that arrived at `at`.
    fn key(&mut self, mut b: Vec<u8>, at: Instant) {
        if self.cur.is_none() {
            let mut focused = false;
            if self.set.cfg.wake_on_focus {
                focused = contains(&b, FOCUS_IN);
                b = remove_all(&remove_all(&b, FOCUS_IN), FOCUS_OUT);
            }
            let after_drawn = self.drawn_at.is_none_or(|d| at > d);
            // a terminal's own replies (cursor reports, device attributes) are not keys
            b = split_replies(&b).1;
            // the checks read what was typed (a win32 key-up is nothing); the thaw keeps the raw bytes
            let typed = to_legacy(&b);
            if !focused && !after_drawn && self.chat == Chat::Deleted {
                return; // typed for the deleted chat, not to start a new one
            }
            if !focused && typed.is_empty() {
            } else if !focused
                && self.q.is_none()
                && (typed == b"q" || typed == b"Q")
                && after_drawn
            {
                self.q = Some((at, typed[0])); // closes unless more keys follow within Q_QUIET
            } else {
                if let Some((_, q)) = self.q {
                    b.insert(0, q); // a waiting q is a wake key too, in order
                }
                // keys typed before the frozen screen was drawn are always wake keys
                let _ = self.thaw(b);
            }
            return;
        }
        if self.waking {
            // The terminal's answers to the new agent's startup queries go now: agents wait for
            // them briefly (qwen-code 200 ms), and the queue waits for their output to go quiet.
            let (replies, rest) = split_replies(&b);
            if let (Some(c), false) = (&self.cur, replies.is_empty()) {
                c.send(replies);
            }
            self.queue.extend_from_slice(&rest);
            return;
        }
        self.send(b);
    }

    fn send(&mut self, b: Vec<u8>) {
        self.last_key = Some(SystemTime::now());
        // A freeze's SIGTERM is out and the agent may exit any moment: keys sent to it now
        // would be lost. Hold them; the exit thaws with them, or they go out once the wait
        // expires with the agent still running (freeze_pending flushes them, in order).
        if self.freeze_pending() {
            self.queue.extend_from_slice(&b);
            return;
        }
        // the agent gets the raw bytes; the tracker reads what the keys typed
        self.unsent.feed(&to_legacy(&b));
        // the first key bounds when a prompt can have been sent; an Enter or an unknown
        // sequence says one may have been (a terminal reply or a lone key does not)
        if self.unsent.take_keyed() {
            self.first_key.get_or_insert(SystemTime::now());
        }
        if self.unsent.take_may_send() && self.prompt_since.is_none() {
            self.prompt_since = self.first_key.or_else(|| Some(SystemTime::now()));
        }
        for line in self.unsent.take_sent() {
            let s = line.trim();
            if s.starts_with("/loop") || s.starts_with("/schedule") {
                // shortcut: never cleared; claude does not show when a loop ends
                self.schedule_pending = true;
            }
        }
        if self.unsent.take_maybe_schedule() {
            self.schedule_pending = true; // an edited line that still starts like one
        }
        if let Some(c) = &self.cur {
            c.send(b);
        }
    }

    /// Whether a freeze still waits for the agent; it expires 2 x the wait after the SIGTERM.
    /// On expiry the agent kept running, so keys held meanwhile go to it.
    fn freeze_pending(&mut self) -> bool {
        // an agent that already exited finishes the freeze: its exit event is on the way
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.at.elapsed() >= 2 * self.set.term_wait)
            && !self.agent_gone()
        {
            self.pending = None;
            let held = mem::take(&mut self.queue);
            if !held.is_empty() {
                self.send(held);
            }
        }
        self.pending.is_some()
    }

    /// Whether the running agent has exited (its exit event may still be queued).
    fn agent_gone(&self) -> bool {
        self.cur.as_ref().is_some_and(|c| c.exit_status().is_some())
    }

    fn last_output(&self) -> Option<SystemTime> {
        let n = self.sinks.last_out.load(Ordering::Relaxed);
        u64::try_from(n)
            .ok()
            .filter(|&n| n > 0)
            .map(|n| UNIX_EPOCH + Duration::from_nanos(n))
    }

    /// Sends queued keys once the thawed agent's first output went quiet.
    fn deliver_when_ready(&mut self) {
        let now = SystemTime::now();
        let since = |t: SystemTime| now.duration_since(t).unwrap_or_default();
        let ready = self
            .last_output()
            .is_some_and(|out| out > self.thaw_at && since(out) >= READY_QUIET);
        if !ready && since(self.thaw_at) < READY_MAX {
            return;
        }
        self.waking = false;
        let queue = mem::take(&mut self.queue);
        if !queue.is_empty() {
            self.send(queue);
        }
    }

    /// After the agent exited: if it failed soon after a thaw, the resume did not work (its
    /// chat is gone, or the agent changed). The pod freezes back with the agent's message left
    /// on screen, so the tab stays and a key tries again.
    fn resume_failed(&mut self) -> bool {
        let soon = SystemTime::now()
            .duration_since(self.thaw_at)
            .is_ok_and(|d| d < THAW_FAIL_WINDOW);
        let failed = self
            .cur
            .as_ref()
            .and_then(Proc::exit_status)
            .is_some_and(|s| !s.success());
        if !(soon && failed) {
            return false;
        }
        let Some(frozen) = self.thawed_from.clone() else {
            return false;
        };
        let Some(mut c) = self.cur.take() else {
            return false;
        };
        c.end(&self.sinks.screen);
        let status = c.exit_status().map_or(1, super::exit_code);
        self.waking = false;
        self.queue.clear();
        // back to the frozen pod as it was (its sid keeps rivals right); a pin set since stays
        self.p = Pod {
            pinned: self.p.pinned,
            ..frozen
        };
        self.save();
        self.sinks
            .screen
            .print(&screen::resume_failed_screen(self.agent.name(), status));
        if self.set.cfg.wake_on_focus {
            self.sinks.screen.focus_on();
        }
        self.drawn_at = Some(Instant::now());
        true
    }

    fn agent_exited(&mut self) -> i32 {
        let Some(mut c) = self.cur.take() else {
            return 1;
        };
        c.end(&self.sinks.screen);
        c.exit_status().map_or(1, super::exit_code)
    }

    /// Forwards `sig` to the agent, waits at most [`HANGUP_WAIT`] for it; returns 128 + `sig`.
    fn hangup(&mut self, sig: i32) -> i32 {
        if let Some(c) = &self.cur {
            c.signal(sig);
            c.wait_exit(HANGUP_WAIT);
        }
        128 + sig
    }

    /// Runs the safety checks on `f` and refreshes what list shows.
    fn evaluate(
        &mut self,
        f: &Facts,
        min_idle: Duration,
        force: Force,
        caller: i32,
    ) -> (Option<String>, Option<Info>) {
        if self.waking {
            return (Some("the agent is starting".into()), None);
        }
        if self.freeze_pending() {
            return (
                Some("a freeze is waiting for the agent to exit".into()),
                None,
            );
        }
        let (t, found) = match &f.found {
            Ok(x) => x,
            Err(e) => return (Some(format!("cannot read the process table: {e}")), None),
        };
        let child = self.p.child;
        let anc = if caller > 0 {
            t.ancestors(caller)
        } else {
            HashSet::new()
        };
        let (info, find_err) = match found {
            Ok(info) => (info.clone(), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let input = safety::Input {
            info: info.clone(),
            find_err,
            unsent: self.unsent.pending(),
            last_key: self.last_key,
            last_output: self.last_output(),
            started: self.p.started.map(SystemTime::from),
            idle_for: min_idle,
            busy_shells: t.busy_shells(child, self.set.bg_min).len(),
            agent_children: t
                .agent_children(t.agent_root(child, &agents::names()), &agents::names())
                .len(),
            caller_is_descendant: anc.contains(&child) || anc.contains(&self.p.id),
            loop_pinned: self.schedule_pending,
            user_pinned: if self.p.pinned {
                UserPin::Yes
            } else {
                UserPin::No
            },
            force,
            now: SystemTime::now(),
        };
        let why = safety::check(&input);
        self.p.mb = i64::try_from(t.tree_mb(child)).unwrap_or(i64::MAX);
        // Go's last-output time starts at time.Unix(0, 0), so its IdleRef is the zero time
        // ("never", list shows ?) only when the busy flag is known; otherwise at least the epoch.
        let idle_ref = safety::idle_ref(&input);
        let known = info.as_ref().is_some_and(|i| i.busy_known);
        self.p.idle_since = (idle_ref != UNIX_EPOCH || !known).then(|| screen::local(idle_ref));
        if let Some(i) = &info {
            self.p.sid.clone_from(&i.sid);
            self.p.title = screen::printable(&i.title);
        }
        (why, info)
    }

    /// Stops the agent if every check passes on `f`; returns why not otherwise.
    fn freeze_with(
        &mut self,
        f: &Facts,
        min_idle: Duration,
        force: Force,
        caller: i32,
    ) -> Option<String> {
        let (mut why, info) = self.evaluate(f, min_idle, force, caller);
        if why.is_none() {
            // check() refuses when info is None, so it is here
            why = info.and_then(|info| self.stop_agent(info, self.p.mb));
        }
        if self.cur.is_some() {
            self.p.why_awake = why.clone().unwrap_or_default();
            self.save();
        }
        why
    }

    fn stop_agent(&mut self, info: Info, mb: i64) -> Option<String> {
        let c = self.cur.as_ref()?;
        c.signal(SIGTERM); // agents save as they go; SIGTERM lets them finish
        let sent = Instant::now();
        if !c.wait_exit(self.set.term_wait) {
            // if it exits soon, the freeze finishes then
            self.pending = Some(Pending { info, mb, at: sent });
            return Some(format!(
                "the agent did not exit within {} s, so it was left running",
                self.set.term_wait.as_secs_f64()
            ));
        }
        let _ = self.finish_freeze(info, mb);
        None
    }

    /// Runs once the agent exited after a freeze's SIGTERM. Says whether the chat survived.
    fn finish_freeze(&mut self, mut info: Info, mb: i64) -> Chat {
        if let Some(mut c) = self.cur.take() {
            c.end(&self.sinks.screen);
        }
        self.pending = None;
        // the agent may have deleted the session as it exited; resuming it would fail
        let home = (!self.p.home.is_empty()).then(|| Path::new(&self.p.home));
        let gone = !info.empty && self.agent.session_gone(home, &self.p.cwd, &info.sid);
        info.empty |= gone;
        let mut title = screen::printable(&info.title);
        if title.is_empty() {
            title = Path::new(&self.p.cwd)
                .file_name()
                .map_or_else(|| self.p.cwd.clone(), |n| n.to_string_lossy().into_owned());
        }
        let now = screen::local(SystemTime::now());
        self.p.state = "frozen".into();
        self.p.resume = self.agent.resume_argv(&self.set.name, &self.p.args, &info);
        self.p.sid = info.sid;
        self.p.title.clone_from(&title);
        self.p.mb = mb;
        self.p.frozen_at = Some(now);
        self.p.why_awake.clear();
        self.p.child = 0;
        self.save();
        let chat = if gone { Chat::Deleted } else { Chat::Saved };
        self.chat = chat;
        let s = screen::frozen_screen(&title, self.agent.name(), mb, now, chat);
        self.sinks.screen.print(&s);
        if self.set.cfg.wake_on_focus {
            self.sinks.screen.focus_on();
        }
        self.drawn_at = Some(Instant::now());
        chat
    }

    /// The agent exited while a freeze waited for it. Keys typed meanwhile are wake keys, as on
    /// the frozen screen, unless the chat they answer is gone: then the screen says so first.
    fn finish_slow_freeze(&mut self, p: Pending) {
        let chat = self.finish_freeze(p.info, p.mb);
        let held = mem::take(&mut self.queue);
        let focused = self.set.cfg.wake_on_focus && contains(&held, FOCUS_IN);
        // a terminal's own reports are not keys, as in key()
        let held = split_replies(&held).1;
        let woken = focused || !to_legacy(&held).is_empty();
        if woken && chat == Chat::Saved {
            let _ = self.thaw(held);
        }
    }

    /// Resumes the session; keys are delivered once the agent is ready.
    fn thaw(&mut self, keys: Vec<u8>) -> io::Result<()> {
        if self.set.cfg.wake_on_focus {
            self.sinks.screen.focus_off();
        }
        self.q = None; // key thaws already put a waiting q in keys; a socket thaw drops it
        self.sinks.screen.print(CLEAR);
        let args = self.p.resume.get(1..).unwrap_or_default().to_vec();
        self.thawed_from = Some(self.p.clone());
        // before the start: a fast agent's first output must not predate the thaw time,
        // or the queued keys would wait the whole READY_MAX
        let now = SystemTime::now();
        if let Err(e) = self.start(&args, self.agent.thaw_env()) {
            if self.set.cfg.wake_on_focus {
                self.sinks.screen.focus_on();
            }
            self.sinks.screen.print(&format!(
                "\r\n   Could not start {}: {e}\r\n   Press any key to try again.   (q: stay closed)\r\n\r\n   ",
                self.set.name
            ));
            return Err(e);
        }
        self.unsent.reset();
        self.last_key = Some(now); // a thaw counts as use
        self.thaw_at = now;
        self.waking = true;
        self.queue = keys;
        Ok(())
    }

    /// Starts a check in the background; [`Loop::tick_facts`] acts on it in the loop.
    fn tick(&mut self) {
        if self.cur.is_none() || self.waking || self.gathering > 0 {
            return;
        }
        if self.set.cfg.idle_minutes <= 0.0
            && self.last_gather.is_some_and(|t| t.elapsed() < LIST_REFRESH)
        {
            return;
        }
        self.last_gather = Some(Instant::now());
        self.gather_in_background(None);
    }

    /// Reads ps and the session store on another thread, so keys never wait on them (a Codex
    /// store lock or `opencode session list` can take seconds). The facts come back as an
    /// event: for a tick, or for the control request `reply` carries.
    fn gather_in_background(&mut self, control: Option<(Request, Sender<Reply>)>) {
        self.gathers += 1;
        self.gathering += 1;
        let (agent, p, generation) = (Arc::clone(&self.agent), self.p.clone(), self.generation);
        let (prompt_since, seq) = (self.prompt_since, self.gathers);
        let mut delay = self.set.test_gather_delay;
        if control.is_some() {
            delay = delay.saturating_add(self.set.test_control_gather_delay);
        }
        let tx = self.sinks.events.clone();
        thread::spawn(move || {
            thread::sleep(delay);
            let f = gather(&*agent, &p, (generation, seq), prompt_since);
            let _ = tx.send(match control {
                None => Event::Facts(f),
                Some((req, reply)) => Event::ControlFacts(req, reply, f),
            });
        });
    }

    fn tick_facts(&mut self, f: &Facts) {
        if f.generation != self.generation || self.cur.is_none() {
            return; // the agent changed meanwhile
        }
        if f.seq <= self.applied {
            return; // a newer gather was acted on already
        }
        self.applied = f.seq;
        if self.set.cfg.idle_minutes > 0.0 && !state::is_paused() {
            let idle = secs(self.set.cfg.idle_minutes * 60.0);
            self.freeze_with(f, idle, Force::No, 0);
            return;
        }
        let (why, _) = self.evaluate(f, DEFAULT_MIN_IDLE, Force::No, 0);
        self.p.why_awake = why.unwrap_or_default();
        self.save();
    }

    /// Answers a check or freeze once its facts arrive. Keys typed while they were gathered
    /// were handled meanwhile, so the checks see them.
    fn control_with_facts(&mut self, r: &Request, f: &Facts) -> Reply {
        let fail = |why: String, p: &Pod| Reply {
            ok: false,
            error: why,
            pod: p.clone(),
        };
        if self.cur.is_none() {
            return fail("already frozen".into(), &self.p);
        }
        if f.generation != self.generation {
            return fail("the agent restarted meanwhile; try again".into(), &self.p);
        }
        if f.seq <= self.applied {
            return fail("newer facts came in meanwhile; try again".into(), &self.p);
        }
        self.applied = f.seq;
        let min_idle = secs(r.min_idle_seconds);
        let force = if r.force { Force::Yes } else { Force::No };
        // a manual freeze still waits for the agent to exit; it ends in a frozen screen
        let why = if r.op == "check" {
            self.evaluate(f, min_idle, force, r.caller).0
        } else {
            self.freeze_with(f, min_idle, force, r.caller)
        };
        match why {
            Some(why) => fail(why, &self.p),
            None => Reply {
                ok: true,
                error: String::new(),
                pod: self.p.clone(),
            },
        }
    }

    fn control(&mut self, r: &Request) -> Reply {
        let fail = |why: String, p: &Pod| Reply {
            ok: false,
            error: why,
            pod: p.clone(),
        };
        match r.op.as_str() {
            "status" => {}
            // With an agent running these come with facts, in control_with_facts.
            "check" | "freeze" => return fail("already frozen".into(), &self.p),
            "thaw" => {
                if self.cur.is_some() {
                    return fail("not frozen".into(), &self.p);
                }
                if let Err(e) = self.thaw(Vec::new()) {
                    return fail(format!("could not start the agent: {e}"), &self.p);
                }
            }
            "pin" => {
                self.p.pinned = true;
                if self.cur.is_some() && self.p.why_awake.is_empty() {
                    self.p.why_awake = "pinned by user".into();
                }
                self.save();
            }
            "unpin" => {
                self.p.pinned = false;
                if self.p.why_awake == "pinned by user" {
                    self.p.why_awake.clear();
                }
                self.save();
            }
            op => return fail(format!("unknown request {op}"), &self.p),
        }
        Reply {
            ok: true,
            error: String::new(),
            pod: self.p.clone(),
        }
    }

    /// Handles a `close` control request. Returns `Some(exit_code)` when the pod should exit.
    fn handle_close(&mut self, r: &Request, reply: &Sender<Reply>) -> Option<i32> {
        if self.cur.is_some() && !r.force {
            let _ = reply.send(Reply {
                ok: false,
                error: "pod is awake; freeze it first or pass --force".into(),
                pod: self.p.clone(),
            });
            return None;
        }
        let _ = reply.send(Reply {
            ok: true,
            error: String::new(),
            pod: self.p.clone(),
        });
        if self.cur.is_some() {
            return Some(self.hangup(SIGTERM));
        }
        if !self.p.resume.is_empty() {
            self.sinks.screen.print(&format!(
                "\r\n   Closed by `cryopod close`. To open it later:\r\n     {}\r\n\r\n",
                screen::shell_quote(&self.p.resume)
            ));
        }
        Some(0)
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// `hay` with every `needle` removed, like Go's `bytes.ReplaceAll(hay, needle, nil)`.
fn remove_all(hay: &[u8], needle: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_sequences_are_removed_in_order() {
        assert_eq!(remove_all(b"a\x1b[Ib\x1b[Oc", FOCUS_IN), b"ab\x1b[Oc");
        assert_eq!(remove_all(b"\x1b[I\x1b[I", FOCUS_IN), b"");
        assert!(contains(b"x\x1b[I", FOCUS_IN));
        assert!(!contains(b"\x1b[", FOCUS_IN));
    }

    #[test]
    fn secs_saturates_like_go() {
        assert_eq!(secs(1.5), Duration::from_millis(1500));
        assert_eq!(secs(-3.0), Duration::ZERO);
        assert_eq!(secs(f64::NAN), Duration::ZERO);
        assert_eq!(secs(1e300), Duration::MAX);
    }
}
