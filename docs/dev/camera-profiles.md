# Camera profiles that people send

A profile arrives as an issue made with the "Camera settings" form
(`.github/ISSUE_TEMPLATE/camera-profile.yml`). This page says how to check it and put it into the
built-in bank, `crates/footagefix-core/profiles/general.json`. What is in a profile:
[the user page](../user/camera-profiles.md). The code: `crates/footagefix-core/src/share.rs`.

## Add one

```sh
gh issue view <number> --json body --jq .body > "$TMPDIR/profile.md"
cargo run -p footagefix -- profiles check "$TMPDIR/profile.md"
cargo run -p footagefix -- profiles add "$TMPDIR/profile.md" --make Fujifilm --model X-T5
cargo test -p footagefix-core --lib -- bank:: share::
```

`check` says which camera and mode it is, and whether the bank has these settings already. `add` puts it at
the end of the bank, so the change to review is one entry. `--make` and `--model` are needed only when the
profile says `unknown`, or names the camera in another way than the bank does. Write the model as the
camera writes it in its files: FootageFix also looks for that name in broken recordings.

Then:

1. Run the quality gate (`docs/testing/quality-gate.md`). A new profile is one more candidate for *every*
   recording of its codec, so it can also change results for other cameras.
2. Change the number of modes in `docs/design/pipeline.md` (the built-in profile bank).
3. Name the issue in the commit, but not the person.

A profile alone does not make a format **Works** or **Lab** (`AGENTS.md`, "What we may claim").

## What the check proves, and what it does not

`check` and `add` read the text, build the bank's form from it, and write the text again. When the two
texts differ, the profile is refused. So a field that is not on the list, a box that is not a decoder
setting, or a text in place of a number cannot get in. The size of the text and of every table is limited.

It does not prove that the numbers are true. Someone can write a profile of a camera that does not exist,
or name the wrong model. When something looks odd, ask for a profile of a second clip.

## Privacy rule

A new field must be a number, a code from a list in the program, or a product name that passes
`share::product_name`. Never copy a box, a string or bytes of unknown meaning from the file. The test
`crates/footagefix/tests/camera_profile.rs` makes clips with a name, a date, a place and a serial number in
many places, and looks for them in the profile and in the bank.
