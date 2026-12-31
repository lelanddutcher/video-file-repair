# Agent mode: repair without showing the files

Status: built, 2026-12-22; in the app since 2026-12-26 (§12). The code is `crates/footagefix-agent`. The
`footagefix` command and the app both use it.
The user guide is `docs/user/agent.md`.

## 1. The problem

A person has a folder of broken videos that they do not want to show anyone. They want an AI
agent to do the repair work: find out what is wrong, choose methods, change settings, compare
results, over many files. The agent must never receive a file name, a path, a date, a location, a
serial number, a title, a picture, a sound, or bytes from which any of those could be rebuilt.
The person gets the repaired files under their real names.

`footagefix diagnose --private` does not solve this. It prints one report, it gives exact sizes
and offsets, and it does nothing about an agent that can open the files itself.

## 2. The parts

```text
 person's side (trusted)                         |  agent's side (not trusted)
                                                 |
 folder of videos ──read only──┐                 |
                               ▼                 |
 output folder ◄──new files── broker ──typed ────┼──► footagefix agent connect ──stdio──► MCP client
                               │      answers    |     (a relay; knows no path)            and agent
                               ▼                 |
                        session folder           |
                 (id → name, audit log, attempts)|
```

- **Broker**: `footagefix agent start <folder> --out <folder>`, or the app (§12). The person runs it. It holds the
  real paths, runs the engine and ffmpeg, and answers requests.
- **Agent**: any MCP client. MCP (Model Context Protocol) is the standard way to give an AI agent
  tools. The agent sees only the broker's answers.
- **Relay**: `footagefix agent connect`. An MCP client starts its servers itself, so the server's
  command line is in the client's settings, where the agent may read it. The relay's command line
  has an address and a key and no path. It copies bytes between the client and the broker.
- **Session folder**: `<out>/.footagefix-agent`, readable by the person only (on Windows: as open as `<out>`). It holds the map from
  ids to names, the audit log, unfinished jobs and the attempts' video files.

A session takes part only with the folders of the present start. What an earlier start had is not opened.

## 3. What is protected, and from whom

**Protected:** names, paths, folder structure, dates, location, device serials, titles and other
metadata text, camera model, pictures, sound, and the media bytes.

**The attacker** is the agent, or anyone who reads its transcript. It may be curious, may be
steered by text it reads elsewhere, and may ask any number of well-chosen questions. It can send
any bytes to the broker. The files may be hostile too: text planted in a file must not reach the
agent, because that text can also be an instruction to it.

**Trusted:** the person's computer, the broker, ffmpeg, and the person.

**Not protected:** see §9.

## 4. Rule 1: only typed values leave

The answer type (`wire::Val`) has no way to hold text made at run time. Its leaves are:

| Leaf | Where its value comes from |
|---|---|
| word | a list in the program (`vocab.rs`); anything else becomes `other` |
| number | a whole number, rounded by a named grid (§5) |
| yes/no | — |
| id | made by the broker from the system's random source |

A name, an error message, a four-character code or a line of ffmpeg output cannot become a leaf.
There is no function for it. Every tool also declares its answer as a schema. Before an answer
is sent, the broker checks the finished JSON against that schema: each key, each word, each
number's grid and each id. An answer that fails is not sent; the agent gets the fixed error
`blocked`. The same schema is published to the client as `outputSchema`, so anyone can read the
complete list of what can leave.

More rules that follow from this:

- **Ids** (`f_…` file, `a_…` attempt, `j_…` job, `g_…` group) are random. They are not a hash of a
  name or of contents. Lists are in id order, so the order says nothing about names or dates.
- **Errors** are codes from the list. The broker never repeats what the agent sent, except the
  request id that JSON-RPC requires.
- **Crashes** are caught. The panic message, which can hold a path, is replaced by fixed text.
- **Process list.** On macOS and Linux every user can read every process's arguments (`ps`). The
  broker therefore hands ffmpeg neutral paths (links named by id in a private folder). When a link
  cannot be made, the step fails; the real path is never used instead. `start`, `names`, `log` and
  `forget` start themselves again without the folder in their arguments; for a few milliseconds
  before that, the command is visible as it was typed. Windows does not show arguments to other
  standard users; real paths are used there.
- **Scratch files.** To test a sound track, the engine writes it to a scratch file and gives that to
  ffprobe; the Canon engine does the same with the first pictures. `/tmp` on Linux is open to every
  user. So each run gets a new temporary folder that only the person can open, and the broker
  refuses to work with an open one. The links are in it too. When the broker ends, it first
  waits for the running work to stop, for at most 10 seconds, and then deletes the folder. Ctrl-C, SIGTERM and
  SIGHUP (a closed terminal window) end it in the same way; a second signal ends it at once. A run that was killed
  leaves the folder behind, still closed; the next `start`, or `forget`, deletes it.
- **Other programs.** The one other program that the broker starts, `/bin/ls` on macOS (§8), gets the folder as its
  working directory, which other users cannot see.
- **Socket folder.** It holds the socket, a mark and nothing else, because a container gets this folder and
  its administrator can open everything in it. It stays when the broker ends, and only `forget` deletes it. So
  nobody else can listen at the address that an agent has in its settings. While a broker runs, it holds a lock on this
  folder. The lock ends with the broker, also after a crash. The mark is the SHA-256 of a secret in the saved session.
  Only the session with that secret uses the folder again or deletes it, and only when nobody has the lock. Otherwise
  `start` makes a new place with a new key. A session of version 0.3.0 or older has no such secret, so it gets a new
  place at its first start. Its old folder is deleted when it holds one socket at which nobody listens and nothing else;
  otherwise it stays.

## 5. Rule 2: numbers are coarse

An exact size or duration can identify a file that someone already has. A list of frame sizes
can identify a film and can reveal speech and movement even without the pictures. So exact
numbers never leave, at any level.

| Grid | `standard` | `strict` |
|---|---|---|
| size (KB), counts of frames and errors | 2 digits (4 700 000) | 1-2-5 steps (5 000 000) |
| seconds | whole seconds to 99, then 2 digits | 1-2-5 steps |
| share of a whole | 1 % | 5 % |
| score (0–1000) | steps of 5 | steps of 25 |
| sound length against picture length | 10 ms | 40 ms |
| positions | 20 bands of 5 % | 10 bands of 10 % |
| picture size, frame rate | the usual class (`2160p`, `29.97`) | three or four classes |
| bit depth, colour sampling, camera maker | shown | hidden |

Shares round so that they stay honest: "recovered" rounds down (100 % means all of it), "damaged"
rounds up (0 % means none).

The agent never needs exact values. The broker has them and does the exact work; the agent
chooses between methods and settings and compares results. Ranks are computed from the exact
scores.

## 6. Rule 3: asking more does not tell more

A coarse answer is no protection if the agent can ask a thousand slightly different questions
and combine the answers. Three things prevent that:

1. **Facts are fixed.** The broker rounds each fact about a file once, when it reads the file, and
   stores only the rounded value for answers. The same question gives the same answer. No noise is added, so
   there is nothing to average away.
2. **There is no "read" tool.** No tool takes a byte offset, a frame number or a time. The only
   request that varies what is measured is a repair attempt. Its settings are choices from short
   lists, and the window to scan moves in steps of 5 % (`strict`: 10 %). The result of a small
   window is cut into fewer bands, one for each 5 % (10 %) of the file, so windows do not
   sharpen the picture.
3. **Attempts are counted.** Each file has a limit: 24 attempts (`strict`: 8). The person can raise
   it (`--attempts`). A cancelled attempt counts too. One that ended because its
   file or the healthy clip was gone does not, although its progress was shown: an agent cannot cause that. The count is saved before the attempt
   starts, so a restart or a crash does not give it back.

So there is a hard ceiling. Each leaf has a known number of possible values, so each answer has
a largest possible information content: the sum of log2 of those numbers. The ceiling for a file
is the facts, plus the clip checks, plus the limit times one attempt. The program computes it from the schemas
(`wire::bits`), `session_info` reports it, and a test fails if it grows past
**1 KB for `standard` and 256 bytes for `strict`** (today: 815 and 222 bytes). One small thumbnail needs more than that, and most of
those bits are spent on facts that say nothing about content.

The ceiling is for one file in one session. These things start a new count, and only the person
can do them: `forget`, another output folder, and a file that was changed, renamed or copied (§11). An
agent that keeps its notes can add the two counts together. A healthy clip lends its settings to
the repairs of other files, so their results also say a little about those settings.

What stays open is **time**, which the ceiling does not include: how long an attempt takes depends
on the file. The broker reports an attempt as finished, and its progress (in steps of 5 %), only
at the next whole second (`strict`: 5 s). No tool shows a result earlier. Reading a file, and the
first `structure_map` and `find_clips` for it, happen once and are not delayed. This reduces the
channel. It does not close it.

## 7. The tools

| Tool | What it does |
|---|---|
| `session_info` | level, protection in force, limits, counts |
| `list_files` | ids with kind, verdict, group, state and best score; filters and pages |
| `diagnose` | the facts of one file, and which methods apply |
| `structure_map` | what each band of the file holds (media, zeros, index), and the main boxes |
| `find_clips` | which healthy files' settings read this file |
| `try_repair` | starts one attempt with a method and settings |
| `batch_repair` | the same for many files |
| `job_status`, `cancel_job`, `resume_job` | long work; a job survives a restart of the broker |
| `compare_attempts` | every attempt on a file, ranked, with its measures |
| `accept`, `accept_best` | give the person this result under the real name |
| `reject`, `reopen` | close a file without a result, or open it again |

A **group** joins files with the same recording settings, without naming the camera. A healthy
file in the same group is the first choice as the healthy clip.

An attempt is measured in numbers: score, share recovered, decode errors, frozen, black, flat
and silent shares, difference between sound and picture length, and one state per band. The
broker decodes the result to a tiny grey picture in memory, computes these numbers, and discards the
picture. Black and silent shares do say a little about content; that is why they are coarse.

## 8. Rule 4: be honest about the boundary

**The broker controls only what it sends.** An agent that runs as the same user, with a shell or
file tools, can open the folder itself. No text in this program can stop that. The broker says
so, in the startup message and in `session_info`, with one of these words:

| `protection` | When | Meaning |
|---|---|---|
| `none` | the agent's side connects as the same user, as the administrator, or as a user in a group that can become the administrator (`sudo`, `admin`, `docker`, …); or stdio | Rules 1–3 hold for these tools only. |
| `folder_open` | another user, but other users can reach the folder, or its drive may ignore permissions | As `none`. The message says what to do. |
| `separate_user` | another user, and no other user can enter the folder | The system enforces the boundary. |
| `not_checked` | the broker cannot tell (a TCP connection) | It depends on the person's set-up. |

The system reports the user at the other end of a local socket, so `separate_user` is a check
and not a claim by the agent. `--require-separate-user` refuses every other connection.

The check has limits:

- It sees the user of the program that connected. If only `agent connect` runs as another user, and
  the agent itself runs as the person, the check is satisfied and the boundary does not exist.
- It is made once, when the agent connects. The person sees when a connection ends, and the weakest protection of
  the ones that are still open.
- A drive must keep to its permissions. macOS ignores ownership on external drives and disk
  images by default: on APFS and exFAT every user then counts as the owner, and can open a folder
  with mode 700. FUSE and Windows network drives make
  their own rules. Such a folder counts as open.
- It knows common administrator groups, not each rule in `/etc/sudoers`.
- Links in the input folder are left out, because they can lead to a file in an open folder.

A new output folder is closed to other users. `scripts/agent-boundary-test.py` tests all this with a
real second account, on macOS and Linux, in CI.

Four ways to make the boundary real, from the simplest:

1. **An agent with no other tools.** For example Claude Code with its built-in tools turned off.
   The agent program enforces it, not the system. The broker cannot check it. The agent program can
   also tell the model things on its own: Claude Code sends the person's `CLAUDE.md`, the output of
   hooks and the current folder. The printed command turns this off (`--restricted`, a neutral
   folder). `scripts/agent-recipe-test.py` runs the printed command in CI and reads what would be sent.
2. **Another user account** on the same computer, with the folder closed to other users, in a login
   session of its own. With `su` the two users share a terminal, and a program can type into it.
3. **A container** that has only the broker's socket, as a user that is not the administrator.
4. **Another machine.** The broker stays on the person's computer; the agent's machine reaches it
   through an SSH tunnel, and has no login on the person's computer.

The broker listens only on a local socket or on 127.0.0.1, never on the network. A connection
needs a 256-bit key. The socket and the port have a key each, and a new address gets a new key: when the
socket's folder was deleted (some systems clean `/tmp`), or the port was taken, somebody else could have
listened at the old one.

For a socket, the ticket also has the number of the person's user. Before the relay sends the key, it checks that
the folder, the socket and the program that listens belong to that user. In a container with user numbers of its own, it
converts the number first. When the container has no number for that user, it accepts only a user without a number.

## 9. What an agent can still learn

- How many files there are, and which share recording settings.
- For each file: the format, codec, picture class, frame rate, sound type, camera maker (not in
  `strict`), rounded size and length, what is broken and roughly where.
- For each attempt: how well it worked, and roughly where it is damaged, frozen, black or silent.
- Timing, as in §6.

Together these can **recognise** a file that the agent's side already knows about, for example one
published clip with an unusual length and format. `strict` makes that much harder; it does not
make it impossible. They cannot rebuild a name, a picture or a sound.

Outside this design:

- What the person types to the agent. If they write "the wedding files", the agent knows.
- What the agent program tells the model on its own (see §8).
- On a shared computer, what every user can see: account names, and command lines of other programs.
- On 127.0.0.1 (always on Windows, elsewhere with `--tcp`): another user of the computer who takes the port while
  the broker is stopped. The relay cannot see who listens there, and would send that program the key. It opens the
  tools, not the files.
- On Windows, the permissions of the output folder. The names and the log are as open as that folder.
- A repaired file that the person then shares. It keeps the recording's own metadata.
- A fault in the operating system, or a person's account that the agent can log in to.

## 10. The audit log

`<out>/.footagefix-agent/audit.jsonl` has one line for each message, in both directions, with
the time and the exact text. All sending goes through one function, which writes the log first. If the log
cannot be written, or was deleted, nothing is sent. `footagefix agent log <out>` prints it. A line that a crash or a
full disk cut is marked there, and the next one starts on a new line.
`forget` refuses while a broker runs, because that broker would go on without a log.

## 11. Data safety

- Originals are opened for reading only.
- Attempts are new files in the session folder. The three best per file are kept until one is accepted.
- `accept` moves the attempt to `<out>/<same subfolder>/<name>_repaired.MP4`. If that name is taken by
  a file that this session did not write, the broker adds a number. It never replaces a file.
- `reopen` and `reject` take an accepted result back. The broker compares size and time first: a
  file that the person changed or put there stays where it is.
- Links are not followed in the output folder, and the session folder may not be a link. So no
  result can land among the originals.
- The output folder may not be inside the input folder, nor the other way round.
- One session belongs to one output folder, and a lock lets one broker at a time work in it, whether the app or
  the command line started it. The app also refuses to start
  when its input folders are not the session's (§12).
- **A changed file is a new file.** A file keeps its id, its facts and its results only while its size and its time
  stay the same, and samples of its contents too. The number of the file on the drive does not decide: a drive can get another one
  when it is connected again, and two cards can have the same one. Otherwise it gets a new id, and starts without
  attempts and without a decision. Two camera cards often have the same folder and the same names: a result of the
  first card never counts for the second one. The samples are the whole first megabyte and 32 pieces of 4 KB from the
  rest. Two files that have the same size, the same time and the same samples count as one.
- **A harmless change costs nothing.** New permissions, a tag, or another number on the drive do not make a file a new one.
- **A file that cannot be read now is away, not changed**, for example because its drive is not connected. It keeps its id. Its items in
  a job have the state `file_missing`, no attempt is counted, and they go on by themselves when it is back. A
  video that was finished before the drive went is kept: the broker compares the samples when the method has read the
  original, before the result is tested.
- **A file that is still being written** is read when its size and its time stay the same for about 5 seconds. Until then it is
  listed without facts and does not hold up the others.
- A file that is gone is in no list, no count and no answer. `names` looks into the folders itself, and shows it to the
  person apart from the others. Its
  result stays in the output folder. When the same file comes back, it has its id and its result again.
- The broker compares the samples at each start, before each attempt, when the original was read, and before a result is
  accepted. Every few seconds it compares only what the system says about each file (size, times, number), and
  looks whether a file or a drive came back.
- **`names` opens no folder only because a saved session names it.** A folder on a server would make the system connect
  there, and Windows can send a proof of the person's password. So `names` decides from the path and the list of
  mounted drives, before it opens anything. It leaves out network drives (unless the output folder is on the same one),
  device folders, the drive that the system is on as a whole, links, and a folder that holds the output folder. Files there
  are shown as "not checked", never as repaired. A camera card that is a whole drive is looked at. While a broker runs, `names` shows
  what that broker found.
  On macOS the names of drives are compared without upper and lower case, and paths under `/System/Volumes` are
  left out: they are a second way to the same drives. When a name with letters outside ASCII could be a network drive, it
  counts as one.
- **No link in a folder of videos is followed**, not even to see where it goes. The type comes from the folder's own list.
- **A saved session is not trusted.** The output folder can come from another computer. A session is refused
  unless each name, key, path, id, word and number in it has the form that this program writes. Paths in it may only lead down
  from the folder they belong to. Facts that do not match the schema are read again. A session of another
  version is refused. `forget` can delete it, and the results stay.
- The program follows no link in the session folder, and unlinks what is in the way of a new file instead of
  writing to it. It deletes a folder outside the output folder only when its name has the generated form, it is a real folder
  of this user, and only the program's own files are in it. It knows its private folder by a random mark that is in the folder
  and in the session, so `forget` also works after the output folder was moved. While a broker uses that folder, nobody
  else deletes it. The mark is deleted last, so a folder that could not be emptied is found again. A temporary folder
  that another program still uses is noted in the session folder (`left.json`): each start and each `forget` tries again,
  and `forget` tells the person. Only the lock counts as use: what somebody else put into a folder of the session is deleted
  with it. `forget` names only folders that it saw, and shows no text from that note. A broker deletes its own folder only when the mark in it is the file that it has locked. A folder of version 1
  has no mark: it is deleted only when its link leads to the session's own folder of attempts.

## 12. In the app

The app has a screen for agent mode (`app/ui/shell/src/agent.rs`, `app/src-tauri/src/agent.rs`). It adds no
second broker and no second set of rules.

```text
 app window ──stdin/stdout── broker process ◄──socket── relay process ──stdio── MCP client
 FootageFix                   FootageFix agent hidden     FootageFix agent connect
 (same program file in all three)
```

**The app starts itself again.** The crate holds the whole command line of agent mode (`cli.rs`). `footagefix`
and the app's program both call it first when their first argument is `agent`. So:

- The broker is a **separate process**, the same as in a terminal. It needs one: the private temporary folder
  and the silent crash text apply to a whole process, and the ordinary part of the app must not share them. If the
  broker crashes, the window stays, and the other way round.
- The **relay** is the app's own program too. A person needs no download, and the bundle has no new program to sign.
- The broker in the app listens on the local socket only (Windows: 127.0.0.1), as is the default on the command line. The
  app has no switch for `--tcp`, `--stdio` or `--attempts`.

**Between the window and the broker** (`host.rs`): the folders go into the broker's environment, not its
arguments. On its standard output the broker writes one JSON line for each event: ready (with the ticket),
the connections (the weakest protection word of all that are open, sent again when one ends), and the counts. No line has a name or a path. The app keeps the broker's
standard input open and sends nothing. When it closes (Stop, the window closes, or the app dies in any way),
the broker cancels its work, saves, and ends. An error is one word from a list; the page has a sentence for each.

**Two folders cannot mix.** The app sets `Config::same_inputs`. If the output folder has a session for other
input folders, `open` fails with `OtherInputs`, before it opens a video or changes the session. The ids, the ticket and the
counts belong to one session.

**A session that is found waits for the person.** When there is one beside the chosen folder, or in the output folder that the person
chose, the screen shows its folders and how many files it has, and asks. Until the answer, no output folder is
chosen, nothing can start, and its names and its log cannot be read. "Start a new one" takes a new folder and leaves the old one
alone. A session that does not pass the checks of §11 is not offered.

**The folders on the screen are the folders in use**, the healthy ones too: each start takes exactly those (§2). While
agent mode is off, the list of files is made from the folders as they are now, with the limits of `names` (§11), so another
card is not shown with the results of the one before. The numbers are shown only while agent mode is on: a saved "Repaired" could be of another
card, and a person could erase a card because of it. While no server runs, or one only starts, the app
looks at the files again at each question. The page asks when the window gets the focus and every few seconds, one
look at a time, and not while the window is hidden. A state such as "Repaired" is shown for 10 seconds from the start of the
look that it comes from. After that the names stay and the states are read again, however slow the drive is.

**What the app keeps to itself:**

- It saves nothing about agent mode: no settings, no **Open Recent**, no job file. After a restart the person
  chooses the folder again, and the session in it is found.
- It writes no name, path or ticket to a log, an error text, the window title, a notification or the "Report this" text.
- The page gets real names only for the list on the screen. It asks for a file by its id, and the
  back-end looks up the path.
- **Copy** copies the commands: the ticket and the path of the FootageFix app, no folder of the person.
- There is a button to show a result in Finder or Explorer, and none to play it. On macOS a player
  started with `open` would have the name in the process list.
- The window for choosing a folder is the system's, which can remember the last folder for the person who uses the computer.
- The screen says first what is protected and what is not. The first set-up on it is an agent with no other tools; the
  stronger ones (§8) come after it, with a link to the guide.

**The bundled ffmpeg** has everything the measures of §7 need. They use the `image2pipe` output, not `rawvideo` and
`s16le`, which that build does not have (`docs/dev/ffmpeg-bundling.md`).

## 13. Tests

- **Leak test**: unique marker strings in file names, folders, MP4 metadata, brand and box codes,
  text in the media, missing and unreadable files, and the environment. The test drives every
  tool and searches every byte that left, and the process list.
- **Property test**: random diagnoses full of random text, and real files with random bytes
  changed. Every answer must pass the schema check, and every string must be a listed word or an id.
- **Ceiling test**: §6.
- **End to end**: a folder of synthetic broken files, repaired by a client that uses only the MCP
  tools. The originals' checksums must not change.
- **Attacks** (`crates/footagefix/tests/agent_attack`): one test for each way around these rules that a
  review found.
- **Sessions and files** (`agent_attack/session.rs`): sessions that were changed, links, two cards with the same names, the
  key after the end.
- **A second user** (`scripts/agent-boundary-test.py`) and **the printed commands**
  (`scripts/agent-recipe-test.py`), on real machines in CI.
- **The app** (`app/src-tauri/tests/agent.rs`): all the tests of the command line again, with the app's program as
  broker and relay. Also a whole session through the app's back-end, two folders that must not mix, a session that
  is found, a session that was changed, a second card, the healthy folders, several connections, a cut log, and
  a broker that must end when the app dies. The two scripts above run with the app's program too.
- **The screen** (`app/ui/e2e`): nothing starts before the answer about a found session, the weakest connection, the focus, what is spoken, what **Copy** copies, that the page asks by id only, and that no name
  is in the title; in four languages.

## 14. Not in the first version

- Card images: recordings found inside one image. They need ids for files that do not exist yet.
- In the app: a higher number of attempts, and a broker that another machine can reach.
- In the app: the states of the files on a very slow drive while agent mode is off. When each look takes more than 10 seconds,
  only the names are shown. The states come when agent mode is on.
