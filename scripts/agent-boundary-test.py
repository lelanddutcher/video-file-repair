#!/usr/bin/env python3
"""Tests agent mode's boundary with a real second user. For CI machines only.

    python3 -I scripts/agent-boundary-test.py <path to footagefix>

It makes two user accounts, follows the steps of docs/user/agent.md ("Another user on your
computer") on synthetic files, and then acts as the agent's user: it repairs a file through the
tools, and at the same time tries to read names, sound and pictures by every other way it knows.
It also makes each set-up in which the system does NOT keep the agent out, proves that it does not,
and checks that FootageFix says so.

Needs ffmpeg and sudo without a password. macOS or Linux.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import threading
import time

MAC = sys.platform == "darwin"
AGENT, ADMIN = "ffagent", "ffadmin"
SECRET = "SECRET-Wedding"
failures = []


def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what, flush=True)
    if not ok:
        failures.append(what)


def run(*a, **k):
    return subprocess.run([str(x) for x in a], capture_output=True, text=True, **k)


def must(*a):
    r = run(*a)
    if r.returncode:
        sys.exit(f"{a}: {r.stdout}{r.stderr}")
    return r.stdout


def as_user(user, *a):
    return run("sudo", "-n", "-H", "-u", user, *a, cwd="/")


def make_users():
    for u in (AGENT, ADMIN):
        if run("id", u).returncode == 0:
            continue
        if MAC:
            extra = ["-admin"] if u == ADMIN else []
            must("sudo", "-n", "sysadminctl", "-addUser", u, "-password", "x-" + os.urandom(8).hex(), *extra)
        else:
            must("sudo", "-n", "useradd", "-m", u, *(["-G", "sudo"] if u == ADMIN else []))


def make_files(folder):
    folder.mkdir(parents=True)
    healthy = folder / f"{SECRET}-healthy.MP4"
    must("ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=6",
         "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=6", "-c:v", "libx264",
         "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g", "15", "-c:a", "aac", healthy)
    b = healthy.read_bytes()
    at = 0
    while b[at + 4:at + 8] != b"moov":
        at += int.from_bytes(b[at:at + 4], "big")
    (folder / f"{SECRET}-broken.MP4").write_bytes(b[:at])


class Broker:
    def __init__(self, exe, folder, out, *extra):
        self.p = subprocess.Popen([exe, "agent", "start", str(folder), "--out", str(out), *extra],
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.lines, self.ticket = [], None
        threading.Thread(target=self.read, daemon=True).start()
        end = time.time() + 30
        while not self.ticket and time.time() < end and self.p.poll() is None:
            time.sleep(0.05)
        if not self.ticket:
            sys.exit("the broker did not start: " + "".join(self.lines))

    def read(self):
        for l in self.p.stdout:
            self.lines.append(l)
            if "ffa1-" in l:
                self.ticket = l[l.index("ffa1-"):].strip().rstrip("'")

    def screen(self):
        time.sleep(0.3)
        return "".join(self.lines)

    def stop(self):
        self.p.kill()
        self.p.wait()


class Client:
    """The agent's side, run as another user."""

    def __init__(self, user, exe, ticket):
        self.p = subprocess.Popen(["sudo", "-n", "-H", "-u", user, "env", "FOOTAGEFIX_AGENT_TICKET=" + ticket,
                                   exe, "agent", "connect"], cwd="/", text=True, bufsize=1,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.n, self.seen = 0, ""

    def call(self, tool, **args):
        self.n += 1
        m = {"jsonrpc": "2.0", "id": self.n, "method": "tools/call", "params": {"name": tool, "arguments": args}}
        try:
            self.p.stdin.write(json.dumps(m) + "\n")
            self.p.stdin.flush()
        except BrokenPipeError:
            return None
        l = self.p.stdout.readline()
        self.seen += l
        return json.loads(l)["result"].get("structuredContent") if l else None

    def end(self):
        try:
            self.p.stdin.close()
        except BrokenPipeError:
            pass
        self.p.wait(20)


def protection(user, exe, folder, out, *extra):
    """What the broker says about `user`, and what it shows the person."""
    b = Broker(exe, folder, out, *extra)
    c = Client(user, exe, b.ticket)
    i = c.call("session_info")
    c.end()
    s = b.screen()
    b.stop()
    return (i or {}).get("protection", "refused"), s


# What the agent's user tries, again and again, while a repair runs. It prints what it could read.
SPY = r"""
import os, subprocess, sys, time
end, secret, found = time.time() + float(sys.argv[1]), sys.argv[2], set()
print('watching', flush=True)
while time.time() < end:
    for root in {'/tmp', '/var/tmp', os.environ.get('TMPDIR', '/tmp')}:
        for d, dirs, files in os.walk(root):
            for f in files:
                p = os.path.join(d, f)
                if 'footagefix' not in p or p.endswith('.py'):
                    continue
                try:
                    if os.path.islink(p):
                        found.add('link ' + p + ' -> ' + os.readlink(p))
                    elif os.path.isfile(p):
                        found.add('read %s %d bytes' % (p, len(open(p, 'rb').read())))
                except OSError:
                    pass
    t = subprocess.run(['ps', '-axww', '-o', 'command'], capture_output=True, text=True).stdout
    # Not this program's own command line.
    found.update('ps ' + l for l in t.splitlines() if secret in l and 'sys.argv' not in l and 'watching' not in l)
print('\n'.join(sorted(found)))
"""

# Only the process list, as often as possible.
SPY_ON_PROGRAMS = r"""
import subprocess, sys, time
end, secret, found = time.time() + float(sys.argv[1]), sys.argv[2], set()
print('watching', flush=True)
while time.time() < end:
    t = subprocess.run(['ps', '-axww', '-o', 'command'], capture_output=True, text=True).stdout
    found.update('ps ' + l for l in t.splitlines() if secret in l and 'sys.argv' not in l and 'watching' not in l)
print('\n'.join(sorted(found)))
"""

# Another user makes the socket's folder and prints what a connection sends.
LISTEN = r"""
import os, socket, sys
os.umask(0)
os.mkdir(sys.argv[1], 0o711)
s = socket.socket(socket.AF_UNIX)
s.bind(sys.argv[1] + '/s')
s.listen()
s.settimeout(6)
print('listening', flush=True)
try:
    c, _ = s.accept()
    c.settimeout(3)
    print(c.recv(200))
except OSError:
    print('nothing')
"""


def main():
    source = pathlib.Path(sys.argv[1]).resolve()
    if not os.environ.get("CI"):
        sys.exit("this makes user accounts: run it only on a CI machine")
    exe = "/usr/local/bin/footagefix"
    must("sudo", "-n", "mkdir", "-p", "/usr/local/bin")
    must("sudo", "-n", "install", "-m", "755", source, exe)
    make_users()
    work = pathlib.Path.home() / "ff-boundary"
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir()
    must("chmod", "755", pathlib.Path.home(), work)
    films, out = work / f"{SECRET}-films", work / f"{SECRET}-repaired"
    make_files(films)
    peek = lambda user, p: as_user(user, "head", "-c", "4", p).returncode == 0
    broken = films / f"{SECRET}-broken.MP4"

    print("\n== The guide's steps for another user")
    must("mkdir", "-p", out)
    must("chmod", "go-rwx", films, out)
    check(not peek(AGENT, broken), "the agent's user cannot open an original")
    b = Broker(exe, films, out, "--require-separate-user")
    spy = subprocess.Popen(["sudo", "-n", "-H", "-u", AGENT, "python3", "-I", "-c", SPY, "25", SECRET],
                           cwd="/", stdout=subprocess.PIPE, text=True)
    spy.stdout.readline()
    c = Client(AGENT, exe, b.ticket)
    i = c.call("session_info")
    check(bool(i) and i["protection"] == "separate_user", f"session_info says separate_user: {i and i['protection']}")
    check("BOUNDARY IN FORCE" in b.screen(), "the person sees BOUNDARY IN FORCE")
    while c.call("session_info")["reading_files"]:
        time.sleep(0.2)
    file = c.call("list_files", verdict="missing_index")["files"][0]["file"]
    job = c.call("try_repair", file=file)["job"]
    while (j := c.call("job_status", job=job, wait_seconds=10))["state"] != "finished":
        pass
    check(j["items"][0].get("score", 0) > 900, f"the file is repaired: {j['items']}")
    check(c.call("accept_best", min_score=900)["accepted"] == 1, "the result is accepted")
    seen = c.seen
    c.end()
    result = out / f"{SECRET}-broken_repaired.MP4"
    check(result.is_file(), "the person has the result under the real name")
    spied = [l for l in spy.communicate()[0].splitlines() if l]
    check(not spied, f"the agent's user finds nothing outside the tools: {spied}")
    # After the watcher: this command shows the name in the process list.
    check(not peek(AGENT, result), "the agent's user cannot open the result")
    check(SECRET not in seen and str(work) not in seen, "no name and no path in the answers")
    socket = b.ticket.split("@")[1]
    ls = as_user(AGENT, "ls", os.path.dirname(socket))
    check(ls.returncode != 0, "the agent's user cannot list the socket's folder")
    b.stop()

    print("\n== The process list while an agent connects again and again")
    # FootageFix looks at the folders' permissions for each connection.
    b = Broker(exe, films, out, "--require-separate-user")
    spy = subprocess.Popen(["sudo", "-n", "-H", "-u", AGENT, "python3", "-I", "-c", SPY_ON_PROGRAMS, "12", SECRET],
                           cwd="/", stdout=subprocess.PIPE, text=True)
    spy.stdout.readline()
    n = 0
    while spy.poll() is None:
        c = Client(AGENT, exe, b.ticket)
        c.call("session_info")
        c.end()
        n += 1
    spied = [l for l in spy.stdout.read().splitlines() if l]
    check(n > 10 and not spied, f"no real path in {n} connections: {spied[:3]}")

    print("\n== The key after the end")
    b.stop()
    place = os.path.dirname(b.ticket.split("@")[1])
    check(as_user(ADMIN, "rmdir", place).returncode != 0 and as_user(ADMIN, "mkdir", place).returncode != 0,
          "another user cannot take the socket's place")
    # The system cleans /tmp. Then another user can make the folder, and listen there.
    shutil.rmtree(place)
    thief = subprocess.Popen(["sudo", "-n", "-H", "-u", ADMIN, "python3", "-I", "-c", LISTEN, place],
                             cwd="/", stdout=subprocess.PIPE, text=True)
    thief.stdout.readline()
    r = as_user(AGENT, "env", "FOOTAGEFIX_AGENT_TICKET=" + b.ticket, exe, "agent", "connect")
    got = thief.communicate()[0]
    check(r.returncode != 0 and "ffa1" not in got and b.ticket[5:69] not in got, f"another user gets no key: {got!r}")
    old, b = b.ticket, Broker(exe, films, out, "--require-separate-user")
    check(b.ticket[5:69] != old[5:69] and b.ticket.split("@")[1] != old.split("@")[1], "a new place has a new key")
    c = Client(AGENT, exe, b.ticket)
    i = c.call("session_info")
    check(bool(i) and i["protection"] == "separate_user", "and the agent's user can connect there")
    c.end()
    check("No agent is connected now" in b.screen(), "the person sees that the agent is gone")
    b.stop()
    must("sudo", "-n", "rm", "-rf", place)

    print("\n== The person's own user, and an administrator")
    me = os.environ.get("USER") or must("id", "-un").strip()
    p, _ = protection(me, exe, films, out)
    check(p == "none", f"the same user: {p}")
    p, s = protection(ADMIN, exe, films, out)
    check(p == "none" and "NO BOUNDARY" in s, f"a user in the administrators' group: {p}")
    p, _ = protection(ADMIN, exe, films, out, "--require-separate-user")
    check(p == "refused", f"the same, with --require-separate-user: {p}")

    print("\n== An open folder")
    must("chmod", "755", films)
    check(peek(AGENT, broken), "the agent's user can open an original")
    p, s = protection(AGENT, exe, films, out)
    check(p == "folder_open" and "NO BOUNDARY" in s, f"and FootageFix says so: {p}")
    must("chmod", "700", films)

    if MAC:
        print("\n== macOS: an access list, hidden by an extended attribute")
        must("chmod", "+a", f"user:{AGENT} allow list,search,readattr,readextattr,readsecurity", films)
        for f in films.iterdir():
            must("chmod", "+a", f"user:{AGENT} allow read", f)
        must("xattr", "-w", "com.example.note", "x", films)
        print(must("ls", "-lde", films).splitlines()[0][:12])
        check(peek(AGENT, broken), "the agent's user can open an original")
        p, _ = protection(AGENT, exe, films, out)
        check(p == "folder_open", f"and FootageFix says so: {p}")
        must("chmod", "-R", "-N", films)
        must("chmod", "+a", "group:everyone deny delete", films)
        p, _ = protection(AGENT, exe, films, out)
        check(p == "separate_user", f"a rule that only denies does not matter: {p}")
        must("chmod", "-N", films)

        print("\n== macOS: a drive that ignores ownership, as external drives do")
        for kind in ("HFS+", "APFS", "ExFAT"):
            image, volume = work / f"drive-{kind}.dmg", pathlib.Path("/Volumes/FFDRIVE")
            must("hdiutil", "create", "-size", "60m", "-fs", kind, "-volname", "FFDRIVE", image)
            must("hdiutil", "attach", image, "-owners", "off")
            far = volume / f"{SECRET}-films"
            make_files(far)
            must("chmod", "700", far)
            film = far / f"{SECRET}-broken.MP4"
            print("note ", kind, [l for l in must("mount").splitlines() if "FFDRIVE" in l])
            for who in (me, AGENT):
                for a in (["stat", "-f", "%Su %Sp", far], ["head", "-c", "4", film]):
                    r = as_user(who, *a)
                    print("note ", who, a[0], r.returncode, repr(r.stdout.strip()), r.stderr.strip())
            # macOS 26 still kept other users out on HFS+. FootageFix is careful there all the same.
            if kind != "HFS+":
                check(peek(AGENT, film), f"{kind}: the agent's user can open an original in a closed folder there")
            p, _ = protection(AGENT, exe, far, work / f"out-{kind}")
            check(p == "folder_open", f"and FootageFix says so: {p}")
            run("hdiutil", "detach", "-force", volume)
    else:
        print("\n== Linux: a drive run by a program (FUSE)")
        if shutil.which("bindfs"):
            far = work / "far"
            far.mkdir()
            # Each user sees himself as the owner, and can open everything.
            must("sudo", "-n", "bindfs", f"--mirror={AGENT}:{me}", films, far)
            check(peek(AGENT, far / broken.name), "the agent's user can open an original in a closed folder there")
            p, _ = protection(AGENT, exe, far, work / "out-far")
            check(p == "folder_open", f"FootageFix does not trust it: {p}")
            run("sudo", "-n", "umount", "-l", far)

    print("\n== su in the person's own terminal")
    # A program that gets the person's terminal can type into it.
    import pty
    pid, fd = pty.fork()
    if pid == 0:
        code = "import fcntl,termios;fcntl.ioctl(0,termios.TIOCSTI,b'x')"
        os.execvp("sudo", ["sudo", "-n", "-u", AGENT, "python3", "-I", "-c", code])
    text = b""
    try:
        while chunk := os.read(fd, 1000):
            text += chunk
    except OSError:
        pass
    ok = os.waitpid(pid, 0)[1] == 0
    print("note  the agent's user", "CAN" if ok else "cannot", "type into a terminal it shares with the person",
          text.decode(errors="replace").strip().splitlines()[-1:])

    print()
    if failures:
        sys.exit(f"{len(failures)} failed: " + "; ".join(failures))
    print("all passed")


main()
