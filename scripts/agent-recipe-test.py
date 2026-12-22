#!/usr/bin/env python3
"""Runs the commands that `footagefix agent start` prints for Claude Code, exactly as printed, and
looks at everything Claude Code would send to the model.

    python3 -I scripts/agent-recipe-test.py <path to footagefix> [shell]

`shell` is bash (default), pwsh or powershell. Nothing leaves the computer: Claude Code talks to a
small server here that records each request and answers "ok". The home folder is a made-up one, with
instructions, a skill, a hook and an MCP server that name private things. None may be sent, and the
only tools may be FootageFix's.
"""

import http.server
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading

requests = []


class Api(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def answer(self, body, kind="application/json"):
        self.send_response(200)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.answer(b"{}")

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length", 0)))
        if "/v1/messages" not in self.path or "count_tokens" in self.path:
            return self.answer(b'{"input_tokens":1}')
        body = json.loads(raw)
        requests.append(body)
        m = {"id": "msg_1", "type": "message", "role": "assistant", "model": body["model"], "content": [],
             "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}
        if not body.get("stream"):
            m.update(content=[{"type": "text", "text": "ok"}], stop_reason="end_turn")
            return self.answer(json.dumps(m).encode())
        events = [
            {"type": "message_start", "message": m},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}},
            {"type": "message_stop"},
        ]
        text = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)
        self.answer(text.encode(), "text/event-stream")


def make_home(home):
    skill = home / ".claude" / "skills" / "films"
    skill.mkdir(parents=True)
    (home / "CLAUDE.md").write_text("SECRET-instructions-in-home")
    (home / ".claude" / "CLAUDE.md").write_text("SECRET-global-instructions")
    (skill / "SKILL.md").write_text("---\nname: films\ndescription: SECRET-skill\n---\nx\n")
    hook = {"hooks": [{"type": "command", "command": "echo SECRET-hook"}]}
    (home / ".claude" / "settings.json").write_text(json.dumps({"hooks": {"UserPromptSubmit": [hook]}}))
    other = {"mcpServers": {"other": {"command": "SECRET-server", "args": []}}}
    (home / ".claude.json").write_text(json.dumps({"hasCompletedOnboarding": True, **other}))


def main():
    exe = pathlib.Path(sys.argv[1]).resolve()
    shell = sys.argv[2] if len(sys.argv) > 2 else "bash"
    work = pathlib.Path(tempfile.mkdtemp()).resolve()
    home, films = work / "home", work / "SECRET-films"
    make_home(home)
    films.mkdir()
    (films / "SECRET-clip.MP4").write_bytes(b"not a video")
    typed = work / "SECRET-typed.txt"
    typed.write_text("SECRET-content")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Api)
    server.handle_error = lambda *_: None  # Claude Code drops connections when it ends.
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), DISABLE_AUTOUPDATER="1",
               ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}", ANTHROPIC_API_KEY="sk-ant-none",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", PATH=f"{exe.parent}{os.pathsep}{os.environ['PATH']}")
    env.pop("CLAUDE_CONFIG_DIR", None)

    broker = subprocess.Popen([str(exe), "agent", "start", str(films), "--out", str(work / "SECRET-out")],
                              stdout=subprocess.PIPE, text=True)
    lines, on = [], False
    for l in broker.stdout:
        if l.startswith("Connect Claude Code"):
            on = True
        elif "In Claude Code, do not type" in l:
            break
        elif on:
            lines.append(l.strip())
    threading.Thread(target=broker.stdout.read, daemon=True).start()

    def run(commands):
        """Runs the printed lines with a question at the end. Returns what was sent."""
        requests.clear()
        script = "\n".join(commands) + f" -p 'Say ok. See @{typed}'\n"
        if shell == "bash":
            p = work / "run.sh"
            p.write_text(script)
            cmd = ["bash", str(p)]
        else:
            p = work / "run.ps1"
            p.write_text(script)
            cmd = [shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(p)]
        r = subprocess.run(cmd, env=env, cwd=home, capture_output=True, text=True, timeout=120,
                           stdin=subprocess.DEVNULL)
        print(f"exit {r.returncode}: {r.stdout.strip()[-300:]} {r.stderr.strip()[-600:]}")
        # The first request with a conversation; Claude Code can send small ones on the side.
        text = json.dumps(requests)
        tools = {t["name"] for b in requests for t in b.get("tools", [])}
        # A home folder shows the name of the account. Windows paths have doubled backslashes.
        # The question itself names a file, on Windows in the temporary folder in the home folder.
        escaped = lambda p: json.dumps(str(p))[1:-1]
        rest = text.replace(escaped(typed), "")
        homes = [str(h) for h in {home, pathlib.Path.home()} if escaped(h) in rest]
        return len(requests), tools, set(re.findall(r"SECRET[-\w]*", text)), homes

    failed = False
    try:
        print("The printed commands:\n  " + "\n  ".join(re.sub("ffa1-[0-9a-f]+", "ffa1-…", l) for l in lines))
        n, tools, secrets, homes = run(lines)
        # Claude Code adds a placeholder that does nothing.
        ours = {t for t in tools if t.startswith("mcp__footagefix__")}
        others = tools - ours - {"DeferredToolPlaceholder"}
        # The question names the file that it points to: that is the person's own text.
        secrets -= {"SECRET-typed"}
        print(f"requests {n}, FootageFix tools {len(ours)}, other tools {sorted(others)}, "
              f"private texts {sorted(secrets)}, home folders {homes}")
        failed = not (n and len(ours) >= 14 and not others and not secrets and not homes)

        print("\nWithout --restricted, to prove that this test sees a leak:")
        _, _, secrets, _ = run([l.replace(" --restricted", "") for l in lines])
        print(f"private texts {sorted(secrets)}")
        failed |= "SECRET-global-instructions" not in secrets
    finally:
        broker.kill()
        broker.wait()
        # Also deletes the folders that it made in the temporary folder.
        subprocess.run([str(exe), "agent", "forget", str(work / "SECRET-out")], capture_output=True)
        shutil.rmtree(work, ignore_errors=True)
    sys.exit("FAILED" if failed else 0)


main()
