# Let an AI agent repair your files without showing them

You have a folder of broken videos that you do not want to show anyone. With **agent mode**, an AI
agent such as Claude Code does the repair work: it finds out what is wrong, tries methods and
settings, compares the results and accepts the good ones. You get the repaired files under their
real names. FootageFix sends the agent no name, path, date, location, serial number, title,
picture or sound.

That is only half of the protection. The other half is that the agent cannot open the files in
another way, and that depends on how you start it. Read [Keep the agent away from the
files](#keep-the-agent-away-from-the-files) before you use this with sensitive videos.

Agent mode is in the desktop app (macOS and Windows) and in the command-line tool (macOS, Windows and
Linux). Both use the same program parts and the same rules.

## How it works

- You start **FootageFix** on the folder. It keeps the real names and does all the work on your computer.
- The agent connects to it and gets a set of tools, for example "diagnose this file" and "try this
  method". (The connection uses MCP, the Model Context Protocol, a common way to give tools to an
  AI agent.)
- The agent sees each file as a random id such as `f_tw5xxwc8bg`. Every answer is made of words from a
  fixed list, rounded numbers, and ids. FootageFix cannot put a name or an error message into an answer.

**FootageFix controls only what its own tools send.** An agent that can run commands as you could
open the folder itself. So give the agent one of the set-ups in [Keep the agent away from the
files](#keep-the-agent-away-from-the-files). Both quick starts below use the first one.

### When not to use agent mode

**Do not use agent mode on a folder or drive that somebody else prepared if your FootageFix is version 0.2.1
or older.** Update first (**Help → Check for Updates…**, or `footagefix --version`). In every version:

- Do not go on with a session that you did not start yourself. Start a new one, with a folder for the repaired files
  of your own.
- Do not use it when you cannot start the agent in one of the ways below. An agent that already has a
  shell on your account can open the folder.

## Quick start with the app

You need FootageFix and [Claude Code](https://claude.com/claude-code). You download nothing else: the
app is also the program that Claude Code starts to reach it.

1. In FootageFix, click **Private agent mode** on the first screen, or choose **Job → Private Agent
   Mode…**.
2. Choose the **folder with the broken videos**, or drop it on the window. FootageFix only reads it.
   Subfolders are included.
3. FootageFix suggests a **folder for the repaired files**: a new folder beside yours, with
   "repaired" after its name. Choose another one if you like. It must be outside the first folder.
   If there is already a session, FootageFix shows for which folders it is and asks. Click **Go on with this
   session** only if you started it yourself, otherwise **Start a new one**.
4. If you have **healthy videos from the same cameras** in another folder, choose that too. Many
   repairs need one. Only the folders on the screen are used.
5. Click **Start agent mode**. The first reading of a large folder takes a while.
6. Open a terminal window (on Windows: PowerShell), not one inside an editor: an editor can tell
   Claude Code which file you have open. In FootageFix, click **Copy** under **Connect Claude Code, with
   no other tools**, paste the commands into the terminal, and press Return. [What the commands
   do](#what-the-commands-do).
7. Claude Code asks whether you trust the folder. Answer yes: it is an empty or public folder, not yours.
8. Ask, for example: *Repair the broken videos in this FootageFix session. Accept the good results and
   tell me what is left.* What you type goes to the agent. Read [what not to type](#what-not-to-type).

Keep FootageFix open while the agent works. The screen shows:

- **Progress**: how many files are repaired, wait for a repair, are healthy, or are closed without a
  result. It also shows which [protection](#keep-the-agent-away-from-the-files) is in force. With several agents,
  that is the weakest one. It changes when an agent leaves.
- **Files and results**: each file under its real name, its state, its id, and a button that shows the
  repaired file in Finder or Explorer. Only you see this list. Do not paste it to the agent.
- **What the agent was told**: every message, exactly as it was sent.

You can use the other parts of FootageFix at the same time. **Agent mode is on** at the top of the
window brings you back.

**Stop** ends agent mode. So does closing FootageFix. The session stays in the folder for the repaired files:
choose the same folder again, click **Go on with this session** and then **Go on**. The commands stay the same until the
system cleans its temporary folder, for example at a restart of the computer. Then copy the new ones. A session
from FootageFix 0.3.0 or older also gets a new ticket once, when you first start it with 0.3.1 or newer: copy the
new commands then.

If you use one card after another, FootageFix does not mix them up, even when folder and file names are the
same. The second card's files are new files without a result. The results of the first card stay in the folder for
the repaired files, and the screen says how many there are.

**Forget the session…** deletes the list of names, the log and the results that were not accepted. The
repaired files and your originals stay. See [Afterwards](#afterwards).

FootageFix does not remember your folders: they are not in **Open Recent**, in the settings or in a log file.
The window in which you choose a folder belongs to the system, which can remember the last folder.

## Quick start with the command line and Claude Code

You need the `footagefix` command, [Claude Code](https://claude.com/claude-code), and `ffmpeg`
(without it, results are not tested).

**1. Start FootageFix on the folder.** Leave this window open.

```sh
footagefix agent start ~/Movies/broken --out ~/Movies/repaired
```

The output folder must be outside the input folder. Subfolders are included. If you have healthy
videos from the same cameras in another folder, add `--healthy <folder>`: many repairs need one.

**2. Connect Claude Code, with no other tools.** Open a second window in a plain terminal, not in
an editor: an editor can tell Claude Code which file you have open. Copy the three commands that
FootageFix printed, all of them. They look like this:

```sh
export FOOTAGEFIX_AGENT_TICKET='ffa1-…'
cd "$(mktemp -d)"
claude --restricted --tools "" --strict-mcp-config --allowedTools "mcp__footagefix" --mcp-config \
  '{"mcpServers":{"footagefix":{"command":"footagefix","args":["agent","connect"]}}}'
```

#### What the commands do

- The **ticket** is the address and the key of your FootageFix. It stays the same for this output folder, until the
  system cleans its temporary folder, for example at a restart of the computer. Then copy the new one. A session
  from FootageFix 0.3.0 or older also gets a new ticket once, at its first start with 0.3.1 or newer.
- `--tools ""` turns off Claude Code's own tools, so the model has no shell and cannot read files.
- `--restricted` leaves out your own settings, hooks and instructions (`CLAUDE.md`). They can name
  your folders, and Claude Code sends them to the model. An old Claude Code does not know this
  option and stops: update it.
- The empty folder matters: Claude Code tells the model which folder it runs in. A folder in your
  home would show the name of your account.
  (On Windows the commands use the public user folder, which has no name in its path.)
- Claude Code asks whether you trust the folder. Answer yes: it is empty.
- The commands that the app shows name the FootageFix app instead of `footagefix`. Only Claude Code reads
  that line. It does not go to the model.

**3. Ask.** For example:

> Repair the broken videos in this FootageFix session. Accept the good results and tell me what is left.

#### What not to type

What you type goes to the agent, so do not describe the videos or name them. In Claude Code, also:

- Do not type a command that starts with `!`. Claude Code runs it for you, and its output goes to
  the agent.
- Do not paste or drop a file, a picture or a file name into the window, and do not type `@`.

**4. Look up the names.** The agent reports ids. To see which file is which:

```sh
cd ~/Movies/repaired
footagefix agent names .
```

The repaired files are in the output folder, in the same subfolders, as `<name>_repaired.MP4`.

FootageFix keeps up to three results for each file until one is accepted, so leave free space for them
on the output drive. Wait until the agent is finished before you use the results: it can take an
accepted result back to try again. A file that you changed stays.

You can stop FootageFix with Ctrl-C at any time. It first stops the running repair and deletes its temporary
files, which can take a few seconds. Start it again with the same command to go on; the
agent can then resume its job. Only the folders of the present command are used: give each `--healthy` folder
again.

If you use one card after another, FootageFix does not mix them up, even when folder and file names are the same. A file that
changed is a new file, with a new id and without a result. `footagefix agent names .` shows earlier files at
the end, with their results.

## Keep the agent away from the files

When an agent connects, FootageFix shows which protection is in force. The first column is the
command line's message, the second is the app's:

| Command line | App | Meaning |
|---|---|---|
| `BOUNDARY IN FORCE` | The system keeps it out of your folders. | The program that connected runs as another user, and the system keeps other users out of your folders. |
| `NO BOUNDARY` | Only its own settings keep it out, or: other users can open your folders. | The agent runs as you or as an administrator, or other users can open the folder. It is kept out only if it has no tools that open files. |
| `NOT CHECKED` | FootageFix cannot check what it can open. | FootageFix cannot see who connects (always so with `--tcp` and on Windows). |

### 1. An agent with no other tools

This is the set-up of both quick starts. Claude Code itself enforces it. FootageFix cannot check it, so it still
shows `NO BOUNDARY`. Do not use it with an agent program that you do not trust, and do not change
the printed command. For another agent program, first make sure that it has no shell, no file tools
and no other MCP servers, and find out what it tells the model about you and your computer.

### 2. Another user on your computer (macOS, Linux)

The system enforces this one, and the agent may have a shell.

1. Make a standard user account for the agent. It must not be an administrator, and on Linux not
   be in a group such as `sudo` or `docker`.
2. Install `footagefix` where that user can run it, for example in `/usr/local/bin`. The app in
   `/Applications` works too: every user can run it. Install the agent program for that user.
3. Keep the videos and the results on the computer's own disk. macOS ignores permissions on most
   external drives (APFS, exFAT) by default, so there every user can open every file. FootageFix
   counts every such drive as open.
4. Close your folders to other users:

   ```sh
   mkdir -p ~/Movies/repaired
   chmod go-rwx ~/Movies/broken ~/Movies/repaired
   ```

   Do the same for each `--healthy` folder.
5. Start FootageFix as yourself, before the agent's user logs in, and let it refuse everyone else. In
   the app, turn on **Accept only an agent that the system keeps out** before you start. On the command line:

   ```sh
   footagefix agent start ~/Movies/broken --out ~/Movies/repaired --require-separate-user
   ```

6. Give the agent's user a session of its own: switch to it in the login window, or use
   `ssh <agent user>@localhost` (on macOS, first turn on Remote Login). Do not use `su` or `sudo`
   in one of your own windows: a program that shares your terminal can type commands into it as you.
7. In that session, set the ticket and start **the agent itself**, not only `footagefix agent connect`.
   The agent may have a shell there.

FootageFix must show `BOUNDARY IN FORCE`. Know what it does not check:

- It checks the permissions of the folders that you gave, when the agent connects. It does not look for
  copies of the videos in other places, such as a backup or a cloud folder.
- An agent with a shell sees what every user of the computer sees: the names of the accounts, and the
  command line of each running program. Do not open the videos in a player, and do not type their
  names in commands, while the agent's user is logged in.
- Links in the input folder are left out.

### 3. A container (Linux)

This set-up and the next one use the command line.

Give the container only the folder of the socket, which is in the ticket after the `@`, and a user
id that is not yours:

```sh
docker run -it --user 12345 --cap-drop ALL --security-opt no-new-privileges \
  -v /tmp/footagefix-agent-…:/tmp/footagefix-agent-…:ro <image>
```

The image needs `footagefix` and your agent. Mount nothing else from your computer, and above all not
the Docker socket. On macOS and Windows, start FootageFix with `--tcp` and
change `127.0.0.1` in the ticket to `host.docker.internal`.

### 4. Another machine

The files stay on your computer. The agent runs on a machine that cannot log in to yours.

1. On your computer: `footagefix agent start ~/Movies/broken --out ~/Movies/repaired --tcp 47800`
2. On your computer, open a tunnel to the agent's machine and leave it open:
   `ssh -a -x -N -R 47800:127.0.0.1:47800 <you>@<agent machine>`
   (`-a` matters: without it, your SSH settings may lend your keys to the agent's machine.)
3. On the agent's machine, set the ticket and start the agent. The ticket works there as it is.

Check that the agent's machine has no SSH key, shared drive or cloud folder that leads to your files.

## Windows

FootageFix prints commands for PowerShell. It listens on `127.0.0.1` and cannot check who connects, so
use set-up 1 or 4. Windows does not show your command lines to other users who are not administrators.

FootageFix does not change permissions on Windows. The list of names and the log are as open as the
output folder. Choose one inside your user folder (`C:\Users\<you>`), which Windows closes to other
users. A folder on another drive is often open to everyone.

## Other MCP clients

In the app, open **Another agent program** and copy the settings from there: the path of the program is
already in them.

Any MCP client that starts a program works. On the command line, the program is `footagefix`, its arguments are `agent connect`,
and the ticket goes into its environment:

```json
{
  "mcpServers": {
    "footagefix": {
      "command": "footagefix",
      "args": ["agent", "connect"],
      "env": { "FOOTAGEFIX_AGENT_TICKET": "ffa1-…" }
    }
  }
}
```

`footagefix agent start … --stdio` serves a client directly, without a ticket. Your folder is then in the
client's settings, where the agent may read it. Use it only for your own programs, not for an agent.

## What the agent learns

- How many files there are, and which ones share picture settings.
- For each file: its type, codec, picture class (`1080p`), frame rate, bit depth, sound type and camera
  maker, its rounded size and length, what is wrong, and in which twentieth of the file.
- For each attempt: how well it worked, and in which twentieth of the result there are errors, a frozen,
  black or flat picture. Also how much is silent, and whether sound and picture have the same length.

This can be enough to **recognise** a file that somebody already knows, for example a published clip
with an unusual length. It is not enough to rebuild a name, a picture or a sound: all answers about
one file together hold less than 1000 bytes of information, however often the agent asks and however
often you restart FootageFix. A new count starts when you delete the session, use another output
folder, or change, rename or copy the file.

The agent can also see how long each step takes. That says a little about a file, for example how
large it is. FootageFix reports results only at full seconds (`--strict`: every 5 seconds), so this is
rough, but it is not part of the 1000 bytes.

For less, use `--strict`: rougher numbers, tenths of the file, 8 attempts instead of 24, no camera maker, no
bit depth. The limit is then 256 bytes for each file. `--attempts <n>` changes the number of attempts, and the limit
with it.

In the app, `--strict` is the switch **Tell the agent less**. Set it before the first start: a session keeps
its level.

To read every message that was sent, open **What the agent was told** in the app, or:

```sh
cd ~/Movies/repaired
footagefix agent log .
```

## Afterwards

The output folder holds a hidden folder, `.footagefix-agent`, with the list of names, the log and the
results that were not accepted. In the app, click **Stop** and then **Forget the session…**. On the command
line, stop FootageFix, then delete it:

```sh
cd ~/Movies/repaired
footagefix agent forget .
```

Use one of these, and do not delete the folder yourself: FootageFix also has a folder in `/tmp`, closed
to other users, with links to your files and sometimes a piece of sound from a repair that was cut
short. Both ways delete both. If another program still uses a folder in `/tmp`, FootageFix says so: use `forget`
again later. A backup or a cloud service may have its own copy of the output folder.

The repaired files stay. Your originals were never changed.

A repaired file can hold the recording's own details, such as its date. Remember this before you share one.

## If something does not work

| You see | Do this |
|---|---|
| `another user listens at the address in this ticket` | Start agent mode again and use the new commands. If you see this again, somebody on this computer tries to get your key. |
| `made by another version of FootageFix` or `damaged or was changed` | The repaired files in the folder stay. Use another output folder, or delete the session: `footagefix agent forget`, or **Forget the session…** in the app. |
| `cannot reach FootageFix` | Start agent mode again in the app, or `footagefix agent start`, and check that the ticket is complete. |
| `FootageFix refused the connection` | The ticket is old or from another output folder, or `--require-separate-user` is on and the agent runs as you. |
| `agent mode already runs on this output folder`, or in the app **Agent mode already runs on this folder** | It is open in another window or a terminal. |
| The app says **Agent mode stopped by itself** | Click **Go on**. The session and the results are still there. |
| `NO BOUNDARY` although the agent runs as another user | Close the folders (step 4), move the files to the computer's own disk (step 3), or take the agent's user out of the administrators. |
| A file is `file_missing` | It cannot be read now. Is the drive connected? The work goes on by itself when it is back. No attempt is lost. |
| `names` or the app says `not checked` | It does not open a network drive or a whole system drive only because the saved session names it. Start agent mode with the same folders: then FootageFix looks. |
| Each repair is `skipped`, after days of work | The system cleaned `/tmp`. Stop FootageFix and start it again. |
| `already has a session at the standard level` | Use another output folder, or `footagefix agent forget`. |
| The agent says `no_attempts_left` | Start again with a higher `--attempts` on the command line. Stop the app's agent mode first. The app has no such setting. |
| Many files are `missing_index` and fail | Add healthy videos from the same camera with `--healthy <folder>`. |
| Results are `not_checked` | On the command line, install `ffmpeg`. The app has its own. |

How it is built, and what it does not protect against: [design and threat
model](../design/agent-privacy.md).
