# Let an AI agent repair your files without showing them

You have a folder of broken videos that you do not want to show anyone. With **agent mode**, an AI
agent such as Claude Code does the repair work: it finds out what is wrong, tries methods and
settings, compares the results and accepts the good ones. You get the repaired files under their
real names. FootageFix sends the agent no name, path, date, location, serial number, title,
picture or sound.

That is only half of the protection. The other half is that the agent cannot open the files in
another way, and that depends on how you start it. Read [Keep the agent away from the
files](#keep-the-agent-away-from-the-files) before you use this with sensitive videos.

Agent mode is part of the command-line tool on macOS, Windows and Linux.

## How it works

- You start **FootageFix** on the folder. It keeps the real names and does all the work on your computer.
- The agent connects to it and gets a set of tools, for example "diagnose this file" and "try this
  method". (The connection uses MCP, the Model Context Protocol, a common way to give tools to an
  AI agent.)
- The agent sees each file as a random id such as `f_tw5xxwc8bg`. Every answer is made of words from a
  fixed list, rounded numbers, and ids. FootageFix cannot put a name or an error message into an answer.

**FootageFix controls only what its own tools send.** An agent that can run commands as you could
open the folder itself. So give the agent one of the set-ups in [Keep the agent away from the
files](#keep-the-agent-away-from-the-files). The quick start below uses the first one.

## Quick start with Claude Code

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

- The **ticket** is the address and the key of your FootageFix. It stays the same for this output folder, until the
  system cleans its temporary folder, for example at a restart of the computer. Then copy the new one.
- `--tools ""` turns off Claude Code's own tools, so the model has no shell and cannot read files.
- `--restricted` leaves out your own settings, hooks and instructions (`CLAUDE.md`). They can name
  your folders, and Claude Code sends them to the model. An old Claude Code does not know this
  option and stops: update it.
- The empty folder matters: Claude Code tells the model which folder it runs in. A folder in your
  home would show the name of your account.
- Claude Code asks whether you trust the folder. Answer yes: it is empty.

**3. Ask.** For example:

> Repair the broken videos in this FootageFix session. Accept the good results and tell me what is left.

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

You can stop FootageFix with Ctrl-C at any time. Start it again with the same command to go on; the
agent can then resume its job. Only the folders of the present command are used: give each `--healthy` folder
again.

If you use one card after another, FootageFix does not mix them up, even when folder and file names are the same. A file that
changed is a new file, with a new id and without a result. `footagefix agent names .` shows earlier files at
the end, with their results.

**Do not use an output folder that somebody else prepared**, for example on a drive or in an archive that you were
given. Use a new folder of your own.

## Keep the agent away from the files

When an agent connects, FootageFix shows which protection is in force:

| Message | Meaning |
|---|---|
| `BOUNDARY IN FORCE` | The program that connected runs as another user, and the system keeps other users out of your folders. |
| `NO BOUNDARY` | The agent runs as you or as an administrator, or other users can open the folder. It is kept out only if it has no tools that open files. |
| `NOT CHECKED` | FootageFix cannot see who connects (always so with `--tcp` and on Windows). |

### 1. An agent with no other tools

This is the quick start. Claude Code itself enforces it. FootageFix cannot check it, so it still
shows `NO BOUNDARY`. Do not use it with an agent program that you do not trust, and do not change
the printed command. For another agent program, first make sure that it has no shell, no file tools
and no other MCP servers, and find out what it tells the model about you and your computer.

### 2. Another user on your computer (macOS, Linux)

The system enforces this one, and the agent may have a shell.

1. Make a standard user account for the agent. It must not be an administrator, and on Linux not
   be in a group such as `sudo` or `docker`.
2. Install `footagefix` where that user can run it, for example in `/usr/local/bin`. Install the
   agent program for that user.
3. Keep the videos and the results on the computer's own disk. macOS ignores permissions on most
   external drives (APFS, exFAT) by default, so there every user can open every file. FootageFix
   counts every such drive as open.
4. Close your folders to other users:

   ```sh
   mkdir -p ~/Movies/repaired
   chmod go-rwx ~/Movies/broken ~/Movies/repaired
   ```

   Do the same for each `--healthy` folder.
5. Start FootageFix as yourself, before the agent's user logs in, and let it refuse everyone else:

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

Any MCP client that starts a program works. The program is `footagefix`, its arguments are `agent connect`,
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

To read every message that was sent:

```sh
cd ~/Movies/repaired
footagefix agent log .
```

## Afterwards

The output folder holds a hidden folder, `.footagefix-agent`, with the list of names, the log and the
results that were not accepted. Stop FootageFix, then delete it:

```sh
cd ~/Movies/repaired
footagefix agent forget .
```

Use this command, and do not delete the folder yourself: FootageFix also has a folder in `/tmp`, closed
to other users, with links to your files and sometimes a piece of sound from a repair that was cut
short. The command deletes both. A backup or a cloud service may have its own copy of the output folder.

The repaired files stay. Your originals were never changed.

A repaired file can hold the recording's own details, such as its date. Remember this before you share one.

## If something does not work

| You see | Do this |
|---|---|
| `another user listens at the address in this ticket` | Start `footagefix agent start` again and use the new ticket. If you see this again, somebody on this computer tries to get your key. |
| `made by another version of FootageFix` or `damaged or was changed` | The repaired files in the folder stay. Use another output folder, or delete the session with `footagefix agent forget`. |
| `cannot reach FootageFix` | Start `footagefix agent start` again, and check that the ticket is complete. |
| `FootageFix refused the connection` | The ticket is old or from another output folder, or `--require-separate-user` is on and the agent runs as you. |
| `agent mode already runs on this output folder` | It is open in another window. |
| `NO BOUNDARY` although the agent runs as another user | Close the folders (step 4), move the files to the computer's own disk (step 3), or take the agent's user out of the administrators. |
| A file is `file_missing` | It cannot be read now. Is the drive connected? The work goes on by itself when it is back. No attempt is lost. |
| `names` says `not checked` | It does not open a network drive or a whole system drive only because the saved session names it. Start agent mode with the same folders: then FootageFix looks. |
| Each repair is `skipped`, after days of work | The system cleaned `/tmp`. Stop FootageFix and start it again. |
| `already has a session at the standard level` | Use another output folder, or `footagefix agent forget`. |
| The agent says `no_attempts_left` | Start again with a higher `--attempts`. |
| Many files are `missing_index` and fail | Add healthy videos from the same camera with `--healthy <folder>`. |
| Results are `not_checked` | Install `ffmpeg`. |

How it is built, and what it does not protect against: [design and threat
model](../design/agent-privacy.md).
