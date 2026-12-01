# FootageFix brand assets

Icon direction "Stitched tear", by the creative desk (approved 2026-11-30). A video frame is torn
along a jagged edge; a cobalt seam (DATfix's bandage blue) stitches it shut, and the play symbol
sits on the clean side. No camera-brand marks. No AI imagery. Fonts: Inter, IBM Plex Mono (OFL).

- `icon.svg`: macOS icon master (squircle). `brand/icon_32.svg`, `brand/icon_16.svg`: hand-drawn
  small masters. `brand/glyph.svg`: transparent glyph, used for the Windows `.ico`.
- App icons in `app/src-tauri/icons/`: `icon.icns` is built with `iconutil` from the desk's PNGs,
  using the hand-drawn 16 and 32 px masters; `icon.ico` comes from the glyph (16–256 px). Do not
  regenerate them with `cargo tauri icon` alone, which would replace the hand-drawn small sizes.
- `brand/readme_banner_1280x320_{light,dark}.png`: README header.
- `brand/social_preview_1280x640{,_dark}.png`: GitHub Settings > General > Social preview (no API).
- `brand/og_1200x630.png`: for a future Pages site.
- Design sources and rebuild steps are kept outside the repo.
