# Accessibility: what is checked, and how

The goal is WCAG 2.2 level AA for the whole flow: add files, repair, read the results, change the
settings.

## Checked by a script

```sh
cd app/ui && trunk build --release
cd app && npm run check:accessibility             # ENGINES=chromium,webkit for both engines
```

The script draws every main screen with invented files, in light and dark, and fails when:

- axe-core finds a problem of WCAG A or AA (contrast 4.5:1, names, roles, structure) or against
  its best practices;
- something reacts to the mouse but not to the keyboard;
- Tab does not reach a control, or the control does not show that it has the focus;
- Settings does not take the focus, keep it while open and give it back;
- the arrow keys, Enter, Esc or Space do not do what the user guide says;
- the player cannot be used without a mouse (play, jump to damage, compare, keep, close);
- progress or the final result is not announced.

Both checks can run in parts, side by side: `ONLY=agent` takes only the screens whose name fits, and
`LANGS=de,ja` only these languages.

`npm run check:languages` finds text that is cut off or lies over other text.

## Rules for new interface code

- Everything a mouse can press is a `<button>`, a link or an input.
- Status always has a word or a shape beside its colour. The wall draws failed files as an outline
  with a diagonal, partly recovered ones half filled, unsupported ones dashed.
- Text in a status colour uses `--otx`, `--t-full`, `--t-partly` or `--t-failed`, not `--oc` or
  `--c-…`: those are for shapes, and too light for text.
- Windows inside the page use `dialog::Dialog`. Rows of tabs and choices use `dialog::arrows` and
  `dialog::roving`.
- Short news goes through `store.say` (shown and spoken) or `store.live` (spoken only).
- Movement stops when the system asks for reduced motion (`app.css`, "Reduced motion").

## Needs a person

A script cannot hear a screen reader. Before a release with interface changes, go through these on
a Mac with VoiceOver and on Windows with NVDA:

1. Start the app, add a folder with a broken file and hear the number of videos found.
2. Reach the file list, move with the arrow keys, and hear name, result and length of each file.
3. Press Repair and hear the progress and the final result, without repeats that get in the way.
4. Open a file's details with Enter, read the tabs, go back with Esc.
5. Change a setting and close Settings with Esc.
6. On Windows, turn on a contrast theme and check that the selection and the focus are visible.
7. On a Mac, turn on Keyboard navigation (System Settings → Keyboard) and go through the app with
   Tab. Without that setting macOS skips buttons in every app that uses a web view; Option+Tab
   still reaches them.

| Date | System and reader | Result |
|---|---|---|
| — | macOS, VoiceOver | not yet done |
| — | Windows, NVDA | not yet done |
