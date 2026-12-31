# Updater: end-to-end test (2026-12-02)

This note records the first test of the app's updater (Sparkle 2.10.1 on macOS, WinSparkle
0.9.4 on Windows). How the updater works and how to repeat the test: `docs/dev/releasing.md`,
"Updates".

## Set-up

- Two test builds of the `feat/sparkle-updater` branch, the same code with two versions: 0.0.9
  (the installed copy) and 0.1.0 (the update). A Tauri config file set each version.
- The 0.1.0 installer was signed with the release key (`sign_update`, ed25519). A local appcast
  offered it, served on `127.0.0.1:8765` on the test machine itself.
- macOS: both apps signed with the Developer ID (not notarized; Sparkle does not need it for a
  local file). Apple silicon build. The feed was set for the run with `-SUFeedURL`.
- Windows: the Windows 11 build host, NSIS setup `.exe` installed per user. The feed was set
  with `FOOTAGEFIX_UPDATE_FEED`; the app ran in the logged-in user's desktop session.

## Results

| Step | macOS | Windows |
|---|---|---|
| The updater loads at start (framework or DLL found, key accepted) | Pass | Pass |
| The old app reads the appcast at start (daily check due) | Pass | Pass |
| It offers 0.1.0 ("FootageFix 0.1.0 is now available—you have 0.0.9") | Pass | Pass (`FOOTAGEFIX_DEV_UPDATE=install` skips the question) |
| It downloads the installer and accepts its ed25519 signature | Pass (`.dmg`) | Pass (setup `.exe`) |
| It installs and starts the new version | Pass: **Install and Relaunch**; the app on disk is 0.1.0, its signature is valid | Pass: the app closed itself, the setup ran with `/P /R /UPDATE`, `footagefix-app.exe` is 0.1.0 and running |
| **Check for Updates…** with no newer version | Pass: "You're up to date! FootageFix 0.1.0 is currently the newest version available." | Not run |

Not tested here: a tampered or unsigned installer (Sparkle and WinSparkle refuse it by
design), an Intel Mac, and the Windows `.msi` (it has no updater path: WinSparkle runs the setup
`.exe`). The test copies, the feed server, the scheduled task and the updater's saved state
were removed afterwards.

## Real update, 0.1.0 to 0.1.1 (2026-12-22)

The published 0.1.0 updated itself to the 0.1.1 release files before 0.1.1 was published. A local
appcast offered them with the release signatures.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.1.0 offers 0.1.1 | Pass: "FootageFix 0.1.1 is now available—you have 0.1.0" (the window appears when the app comes to the front) | Pass (`FOOTAGEFIX_DEV_UPDATE=install` skips the first question) |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: **Install and Relaunch**; 0.1.1, notarized, running | Pass: **Install update**; 0.1.1, running |

## Real update, 0.1.1 to 0.2.0 (2026-12-25)

The published 0.1.1 updated itself to the 0.2.0 release files before 0.2.0 was published, in the same way.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.1.1 offers 0.2.0 | Pass | Pass |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: 0.2.0, notarized, running | Pass: 0.2.0, running |

## Real update, 0.2.0 to 0.2.1 (2026-12-25)

The same test with the 0.2.1 release files. The Windows feed was published first; the Mac feed waited for its test.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.2.0 offers 0.2.1 | Pass | Pass |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: 0.2.1, notarized, running | Pass: 0.2.1, running |

## Real update, 0.2.1 to 0.2.2 (2026-12-26)

The same test with the 0.2.2 release files, on both systems before 0.2.2 was published.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.2.1 offers 0.2.2 | Pass | Pass |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: 0.2.2, notarized, running | Pass: 0.2.2, running |

## Real update, 0.2.2 to 0.3.0 (2026-12-30)

The same test with the 0.3.0 release files, on both systems before 0.3.0 was published.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.2.2 offers 0.3.0 | Pass | Pass |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: 0.3.0, notarized, running | Pass: 0.3.0, running |

## Real update, 0.3.0 to 0.3.1 (2026-12-31)

The same test with the 0.3.1 release files, on both systems before 0.3.1 was published.

| Step | macOS | Windows (clean GitHub machine, `update-test` workflow) |
|---|---|---|
| 0.3.0 offers 0.3.1 | Pass | Pass |
| Download, signature accepted | Pass | Pass |
| Install and restart | Pass: 0.3.1, notarized, running | Pass: 0.3.1, running |
