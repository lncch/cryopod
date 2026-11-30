"""Tests for cryopod. Run: python3 -m unittest discover -s tests -v"""
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRYOPOD = os.path.join(ROOT, "cryopod")
FAKE = os.path.join(ROOT, "tests", "fake")


def load(state):
    os.environ["CRYOPOD_STATE"] = state
    loader = importlib.machinery.SourceFileLoader("cryopod_mod", CRYOPOD)
    spec = importlib.util.spec_from_loader("cryopod_mod", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


CLAUDE_HELP = """Usage: claude [options] [command] [prompt]

Options:
  -c, --continue                        Continue the most recent conversation
  -p, --print                           Print response and exit
  -r, --resume [value]                  Resume a conversation by session ID or
                                        --resume <id> to pick the session)
  --model <model>                       Model for the current session
  --allowedTools, --allowed-tools <tools...>  Tools to allow

Commands:
  mcp                                   Configure and manage MCP servers
  plugin|plugins                        Manage plugins
  install [options] [target]            Install the native build. Use
                                        `claude install` to (requires a flag)
"""

CODEX_HELP = """Usage: codex [OPTIONS] [PROMPT]

Commands:
  exec        Run Codex non-interactively [aliases: e]
  resume      Resume a previous interactive session

Options:
  -c, --config <key=value>
          Override a configuration value
  -m, --model <MODEL>
          Model the agent should use
"""

YARGS_HELP = """opencode [project]

Commands:
  opencode run [message..]     run opencode with a message
  opencode [project]           start opencode tui                    [default]

Options:
  -m, --model         model to use                                    [string]
  -c, --continue      continue the last session                      [boolean]
  -s, --session       session id to continue                          [string]
      --cors          additional domains                [array] [default: []]
"""


class HelpParsing(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.cp = load(self.tmp)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_commander_style(self):
        flags, cmds = self.cp.parse_help(CLAUDE_HELP, "claude")
        self.assertEqual(flags["-r"], "optional")
        self.assertEqual(flags["--model"], "value")
        self.assertEqual(flags["--allowed-tools"], "many")
        self.assertEqual(flags["-p"], "bool")
        self.assertEqual(cmds, {"mcp", "plugin", "plugins", "install"})

    def test_clap_style(self):
        flags, cmds = self.cp.parse_help(CODEX_HELP, "codex")
        self.assertEqual(flags["-m"], "value")
        self.assertEqual(flags["-c"], "value")
        self.assertEqual(cmds, {"exec", "e", "resume"})

    def test_yargs_style(self):
        flags, cmds = self.cp.parse_help(YARGS_HELP, "opencode")
        self.assertEqual(flags["-m"], "value")
        self.assertEqual(flags["-c"], "bool")
        self.assertEqual(flags["--cors"], "many")
        self.assertEqual(cmds, {"run"})


class CleanArgs(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.cp = load(self.tmp)
        self.flags, _ = self.cp.parse_help(CLAUDE_HELP, "claude")
        self.drop = self.cp.Claude.drop

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def clean(self, args):
        return self.cp.clean_args(args, self.flags, self.drop)

    def test_prompt_is_never_kept(self):
        self.assertEqual(self.clean(["fix the bug"]), [])
        self.assertEqual(self.clean(["--model", "opus", "fix it"]), ["--model", "opus"])
        self.assertEqual(self.clean(["--model", "opus", "--", "fix it"]), ["--model", "opus"])

    def test_resume_flags_are_dropped_with_their_value(self):
        self.assertEqual(self.clean(["-r", "abc", "--model", "x"]), ["--model", "x"])
        self.assertEqual(self.clean(["--resume=abc", "-c"]), [])

    def test_optional_value_flag_does_not_swallow_a_prompt(self):
        flags = dict(self.flags, **{"--debug": "optional"})
        self.assertEqual(self.cp.clean_args(["--debug", "do it"], flags, self.drop), ["--debug"])

    def test_unknown_flags_are_kept(self):
        self.assertEqual(self.clean(["--dangerously-skip-permissions"]), ["--dangerously-skip-permissions"])

    def test_keep_positionals_for_project_folders(self):
        flags, _ = self.cp.parse_help(YARGS_HELP, "opencode")
        out = self.cp.clean_args(["proj", "-s", "old", "-m", "a/b"], flags, self.cp.OpenCode.drop,
                                 keep_positionals=True)
        self.assertEqual(out, ["proj", "-m", "a/b"])


class Detection(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.cp = load(os.path.join(self.tmp, "state"))
        self.now = time.time()

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_claude_reads_its_pid_file(self):
        home = os.path.join(self.tmp, "claude")
        os.makedirs(os.path.join(home, "sessions"))
        os.makedirs(os.path.join(home, "projects", "x"))
        with open(os.path.join(home, "sessions", "4242.json"), "w") as f:
            json.dump(dict(pid=4242, sessionId="s-1", name="chat", status="busy"), f)
        open(os.path.join(home, "projects", "x", "s-1.jsonl"), "w").close()
        info = self.cp.Claude("claude").find(dict(child=4242, home=home, cwd="/w", started=self.now))
        self.assertEqual((info["sid"], info["title"], info["busy"], info["empty"]), ("s-1", "chat", True, False))

    def test_claude_with_no_transcript_restarts_fresh(self):
        home = os.path.join(self.tmp, "claude")
        os.makedirs(os.path.join(home, "sessions"))
        with open(os.path.join(home, "sessions", "7.json"), "w") as f:
            json.dump(dict(pid=7, sessionId="s-2", status="idle"), f)
        info = self.cp.Claude("claude").find(dict(child=7, home=home, cwd="/w", started=self.now))
        self.assertTrue(info["empty"])

    def codex_db(self, rows):
        home = os.path.join(self.tmp, "codex")
        os.makedirs(home)
        con = sqlite3.connect(os.path.join(home, "state_5.sqlite"))
        con.execute("CREATE TABLE threads (id TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER,"
                    " created_at_ms INTEGER, updated_at_ms INTEGER, source TEXT, title TEXT,"
                    " first_user_message TEXT, archived INTEGER)")
        for r in rows:
            con.execute("INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,0)", r)
        con.commit()
        con.close()
        return home

    def test_codex_picks_the_session_born_after_start(self):
        t = int(self.now * 1000)
        home = self.codex_db([
            ("old", "/w", 0, 0, t - 3600_000, t - 3600_000, "cli", "old", ""),
            ("new", "/w", 0, 0, t + 1000, t + 5000, "cli", "", "hello there"),
            ("bot", "/w", 0, 0, t + 2000, t + 2000, "exec", "", ""),
            ("far", "/elsewhere", 0, 0, t + 1000, t + 1000, "cli", "", ""),
        ])
        info = self.cp.Codex("codex").find(dict(home=home, cwd="/w", started=self.now))
        self.assertEqual((info["sid"], info["title"]), ("new", "hello there"))

    def test_codex_refuses_to_guess(self):
        t = int(self.now * 1000)
        home = self.codex_db([("a", "/w", 0, 0, t + 1000, t, "cli", "", ""),
                              ("b", "/w", 0, 0, t + 2000, t, "cli", "", "")])
        with self.assertRaises(self.cp.Ambiguous):
            self.cp.Codex("codex").find(dict(home=home, cwd="/w", started=self.now))

    def test_codex_falls_back_to_the_resumed_id(self):
        t = int(self.now * 1000)
        home = self.codex_db([("old", "/w", 0, 0, t - 9_000_000, t, "cli", "x", "")])
        info = self.cp.Codex("codex").find(dict(home=home, cwd="/w", started=self.now, recorded="old"))
        self.assertEqual(info["sid"], "old")

    def test_gemini_reads_chat_files_for_this_folder(self):
        home = os.path.join(self.tmp, "gemini")
        for proj, cwd in (("p1", "/w"), ("p2", "/other")):
            os.makedirs(os.path.join(home, "tmp", proj, "chats"))
            with open(os.path.join(home, "tmp", proj, ".project_root"), "w") as f:
                f.write(cwd)
        start = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(self.now + 1))
        with open(os.path.join(home, "tmp", "p1", "chats", "session-a.jsonl"), "w") as f:
            f.write(json.dumps(dict(sessionId="g-1", startTime=start, kind="main")) + "\n")
        with open(os.path.join(home, "tmp", "p2", "chats", "session-b.jsonl"), "w") as f:
            f.write(json.dumps(dict(sessionId="g-2", startTime=start, kind="main")) + "\n")
        info = self.cp.Gemini("gemini").find(dict(home=home, cwd="/w", started=self.now))
        self.assertEqual(info["sid"], "g-1")

    def test_opencode_uses_session_list(self):
        fake = os.path.join(self.tmp, "opencode")
        t = int(self.now * 1000)
        rows = [dict(id="ses_new", title="t", created=t + 500, updated=t + 900, directory=self.tmp),
                dict(id="ses_old", title="o", created=t - 999_999, updated=t, directory=self.tmp)]
        with open(fake, "w") as f:
            f.write("#!/bin/sh\ncat <<'X'\n" + json.dumps(rows) + "\nX\n")
        os.chmod(fake, 0o755)
        agent = self.cp.OpenCode(fake)
        agent.help = lambda sub=(): ({"-s": "value"}, set())
        info = agent.find(dict(cwd=self.tmp, started=self.now, args=[]))
        self.assertEqual(info["sid"], "ses_new")


def tmux(*args):
    return subprocess.run(["tmux", *args], capture_output=True, text=True)


@unittest.skipUnless(shutil.which("tmux"), "needs tmux")
class EndToEnd(unittest.TestCase):
    """A real pod in a tmux terminal, with a fake claude that records each start."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.session = f"cryopod-test-{os.getpid()}"
        self.log = os.path.join(self.tmp, "starts.jsonl")
        self.env = dict(os.environ, PATH=FAKE + os.pathsep + os.environ["PATH"],
                        CLAUDE_CONFIG_DIR=os.path.join(self.tmp, "claude"),
                        CRYOPOD_STATE=os.path.join(self.tmp, "state"), FAKE_LOG=self.log)
        cmd = (f"env PATH='{self.env['PATH']}' CLAUDE_CONFIG_DIR='{self.env['CLAUDE_CONFIG_DIR']}' "
               f"CRYOPOD_STATE='{self.env['CRYOPOD_STATE']}' FAKE_LOG='{self.log}' "
               f"{sys.executable} {CRYOPOD} run claude --model opus 'first prompt'; sleep 30")
        tmux("new-session", "-d", "-s", self.session, "-x", "120", "-y", "30", cmd)
        self.wait(lambda: len(self.starts()) == 1, "agent did not start")

    def tearDown(self):
        tmux("kill-session", "-t", self.session)
        shutil.rmtree(self.tmp)

    def starts(self):
        try:
            with open(self.log) as f:
                return [json.loads(x) for x in f]
        except OSError:
            return []

    def wait(self, test, msg, timeout=15):
        end = time.time() + timeout
        while time.time() < end:
            if test():
                return
            time.sleep(0.2)
        self.fail(msg + "\n" + self.screen())

    def screen(self):
        return tmux("capture-pane", "-pt", self.session).stdout

    def cli(self, *args):
        return subprocess.run([sys.executable, CRYOPOD, *args], capture_output=True, text=True,
                              env=self.env).stdout

    def pod_id(self):
        pods = os.listdir(os.path.join(self.tmp, "state", "pods"))
        return [p[:-5] for p in pods if p.endswith(".json")][0]

    def test_freeze_and_thaw(self):
        pid = self.pod_id()
        first = self.starts()[0]
        self.assertIn("first prompt", first["argv"])

        # Used a moment ago: a plain freeze must refuse.
        self.assertIn("skipped, used", self.cli("freeze", pid))

        out = self.cli("freeze", pid, "--force")
        self.assertIn("frozen", out)
        self.wait(lambda: "Press Enter to thaw" in self.screen(), "no frozen screen")
        self.assertIn("frozen", self.cli("list"))

        # Thaw from the command line: same session, flags kept, prompt not sent again.
        self.assertIn("thawed", self.cli("thaw", pid))
        self.wait(lambda: len(self.starts()) == 2, "agent did not restart")
        second = self.starts()[1]
        self.assertEqual(second["argv"], ["--model", "opus", "--resume", first["sid"]])
        self.assertEqual(second["sid"], first["sid"])

        # Thaw by pressing Enter in the frozen tab.
        self.cli("freeze", pid, "--force")
        self.wait(lambda: "Press Enter to thaw" in self.screen(), "no frozen screen")
        tmux("send-keys", "-t", self.session, "Enter")
        self.wait(lambda: len(self.starts()) == 3, "Enter did not thaw")
        self.assertEqual(self.starts()[2]["argv"], ["--model", "opus", "--resume", first["sid"]])

        # q then Enter: stay closed, the pod goes away, the resume command is shown.
        self.cli("freeze", pid, "--force")
        self.wait(lambda: "Press Enter to thaw" in self.screen(), "no frozen screen")
        tmux("send-keys", "-t", self.session, "q", "Enter")
        self.wait(lambda: "Left closed" in self.screen(), "q did not leave it closed")
        self.assertIn(f"--resume {first['sid']}", self.screen().replace("\n", ""))
        self.wait(lambda: not os.listdir(os.path.join(self.tmp, "state", "pods")), "pod file left behind")


if __name__ == "__main__":
    unittest.main()
