# Let an AI agent repair your files without showing them

You have a folder of broken videos that you do not want to show anyone. With **agent mode**, an AI
agent such as Claude Code does the repair work: it finds out what is wrong, tries methods and
settings, compares the results and accepts the good ones. You get the repaired files under their
real names. The agent gets no name, path, date, location, serial number, title, picture or sound.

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

**2. Connect Claude Code, with no other tools.** Open a second window. Copy the three commands that
FootageFix printed. They look like this:

```sh
export FOOTAGEFIX_AGENT_TICKET='ffa1-…'
mkdir -p ~/footagefix-agent && cd ~/footagefix-agent
claude --tools "" --strict-mcp-config --allowedTools "mcp__footagefix" --mcp-config \
  '{"mcpServers":{"footagefix":{"command":"footagefix","args":["agent","connect"]}}}'
```

- The **ticket** is the address and the key of your FootageFix. It stays the same for this output folder.
- `--tools ""` turns off Claude Code's own tools, so it has no shell and cannot read files.
- The empty folder matters: Claude Code tells the model which folder it runs in.

**3. Ask.** For example:

> Repair the broken videos in this FootageFix session. Accept the good results and tell me what is left.

Do not describe the videos or name them. What you type goes to the agent.

**4. Look up the names.** The agent reports ids. To see which file is which:

```sh
footagefix agent names ~/Movies/repaired
```

The repaired files are in the output folder, in the same subfolders, as `<name>_repaired.MP4`.

FootageFix keeps up to three results for each file until one is accepted, so leave free space for them
on the output drive.

You can stop FootageFix with Ctrl-C at any time. Start it again with the same command to go on; the
agent can then resume its job.

## Keep the agent away from the files

When an agent connects, FootageFix shows which protection is in force:

| Message | Meaning |
|---|---|
| `BOUNDARY IN FORCE` | The agent runs as another user, and the system keeps other users out of your folders. |
| `NO BOUNDARY` | The agent runs as you or as an administrator, or other users can open the folder. It is kept out only if it has no tools that open files. |
| `NOT CHECKED` | FootageFix cannot see who connects (always so with `--tcp`, `--stdio` and on Windows). |

### 1. An agent with no other tools

This is the quick start. Claude Code itself enforces it. FootageFix cannot check it, so it still
shows `NO BOUNDARY`. Do not use it with an agent program that you do not trust.

### 2. Another user on your computer (macOS, Linux)

The system enforces this one, and the agent may have a shell.

1. Make a standard user account (not an administrator) for the agent.
2. Close your folders to other users:
   `chmod go-rwx ~/Movies/broken ~/Movies/repaired`
3. Start FootageFix as yourself, and let it refuse everyone else:

   ```sh
   footagefix agent start ~/Movies/broken --out ~/Movies/repaired --require-separate-user
   ```

4. Log in as the agent's user in another window (`su - <agent user>`), set the ticket, and start
   the agent there. It needs only `footagefix agent connect`.

FootageFix must show `BOUNDARY IN FORCE`. It checks the permissions of the folders that you gave.
It does not look for copies of the videos in other places.

### 3. A container (Linux)

Give the container only the folder of the socket, which is in the ticket after the `@`, and a user
id that is not yours:

```sh
docker run -it --user 12345 -v /tmp/footagefix-agent-…:/tmp/footagefix-agent-… <image>
```

The image needs `footagefix` and your agent. On macOS and Windows, start FootageFix with `--tcp` and
change `127.0.0.1` in the ticket to `host.docker.internal`.

### 4. Another machine

The files stay on your computer. The agent runs on a machine that cannot log in to yours.

1. On your computer: `footagefix agent start ~/Movies/broken --out ~/Movies/repaired --tcp 47800`
2. On your computer, open a tunnel to the agent's machine and leave it open:
   `ssh -N -R 47800:127.0.0.1:47800 <you>@<agent machine>`
3. On the agent's machine, set the ticket and start the agent. The ticket works there as it is.

Check that the agent's machine has no SSH key, shared drive or cloud folder that leads to your files.

## Windows

FootageFix prints commands for PowerShell. It listens on `127.0.0.1` and cannot check who connects.
Windows does not show your command lines to other users who are not administrators.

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
client's settings, where the agent may read it. Use it only for your own programs.

## What the agent learns

- How many files there are, and which ones share picture settings.
- For each file: its type, codec, picture class (`1080p`), frame rate, bit depth, sound type and camera
  maker, its rounded size and length, what is wrong, and in which twentieth of the file.
- For each attempt: how well it worked, and in which twentieth of the result there are errors, a frozen,
  black or flat picture. Also how much is silent, and whether sound and picture have the same length.

This can be enough to **recognise** a file that somebody already knows, for example a published clip
with an unusual length. It is not enough to rebuild a name, a picture or a sound: all answers about
one file together hold less than 1000 bytes of information, however often the agent asks.

For less, use `--strict`: rougher numbers, tenths of the file, 8 attempts instead of 24, no camera maker, no
bit depth. The limit is then 256 bytes for each file. `--attempts <n>` changes the number of attempts, and the limit
with it.

To read every message that was sent:

```sh
footagefix agent log ~/Movies/repaired
```

## Afterwards

The output folder holds a hidden folder, `.footagefix-agent`, with the list of names, the log and the
results that were not accepted. To delete it:

```sh
footagefix agent forget ~/Movies/repaired
```

The repaired files stay. Your originals were never changed.

A repaired file can hold the recording's own details, such as its date. Remember this before you share one.

## If something does not work

| You see | Do this |
|---|---|
| `cannot reach FootageFix` | Start `footagefix agent start` again, and check that the ticket is complete. |
| `FootageFix refused the connection` | The ticket is from another output folder, or `--require-separate-user` is on and the agent runs as you. |
| `agent mode already runs on this output folder` | It is open in another window. |
| `already has a session at the standard level` | Use another output folder, or `footagefix agent forget`. |
| The agent says `no_attempts_left` | Start again with a higher `--attempts`. |
| Many files are `missing_index` and fail | Add healthy videos from the same camera with `--healthy <folder>`. |
| Results are `not_checked` | Install `ffmpeg`. |

How it is built, and what it does not protect against: [design and threat
model](../design/agent-privacy.md).
