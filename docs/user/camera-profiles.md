# Share your camera's settings

FootageFix can repair many cut-off files without a healthy clip, because it has the settings of many
cameras built in. For some makers it has only a few: Fujifilm, Nikon, Panasonic and Google. For most
dashcams it has none. You can add yours without sending any video.

A **camera profile** is a short text, usually a few kilobytes. FootageFix makes it from a healthy clip.

## Send a profile

You need a healthy MP4 or MOV file, straight from the camera. A clip of a few seconds is enough. A copy
that an editing app saved, or that a website converted, does not help.

1. Drop the clip into FootageFix.
2. Press **Share camera settings…**. When you dropped several files, click the healthy one first; the
   button is in its details.
3. Read the text. The window shows all of it. Check the lines `make` and `model`.
4. Press **Copy and open the form**. Your browser opens an empty form on GitHub. Paste the text, write
   your camera's name and post it.

FootageFix sends nothing by itself. If it already has your camera's settings, the window says so.

On the command line:

```sh
footagefix profiles export clip.MOV
footagefix profiles export clip.MOV --make Fujifilm --model X-T5 -o profile.json
```

One profile is for one recording mode. If you film in 4K and in Full HD, send one of each.

## What is in it

| Field | What it says |
|---|---|
| `make`, `model` | The camera, when the clip names it and the name looks like a product. Else `unknown`. |
| `summary` | The mode in words, made from the fields below. |
| `exported_with` | The app that seems to have written the file. Missing for most camera files. |
| `file_type`, `clock` | The kind of file, and how finely it counts time. |
| `tracks` | One entry each for the picture, the sound, the timecode and the camera's data. |
| `settings` | What a decoder must know, by name, in hexadecimal. `avcC` and `hvcC` are the picture's, `esds` is the sound's, `colr` is the colour space. |
| `sample_ticks` | How long one frame or piece of sound is. For a timecode it is always one frame, because its real length would be that of your clip. |
| `sample_bytes`, `sample_range`, `sample_sizes` | How big one is. When the size varies: the smallest, the average and the largest, rounded. The exact sizes are there only for the camera's own data tracks, never for picture or compressed sound. |
| `layout` | In which order the camera writes its tracks, for the start of the clip. `1:30` is 30 pieces of track 1; `+512` is 512 bytes that belong to no track. |
| `keyframes_marked` | Whether the camera marks the frames that a player can start from. |

## What is not in it

Picture, sound, thumbnails, file and folder names, dates, places (GPS), serial numbers, the owner's name,
titles, comments, track names, and colour profiles with text.

FootageFix does not delete these from a copy of your file's header. It writes a new text from a fixed list
of settings, and these are not on the list. Even inside the decoder settings, it keeps only the parts a
decoder needs.

Three things to know:

- The profile says which camera you have. Your GitHub name stands next to it.
- The size of each frame would be like a fingerprint of your clip, so the profile has only the rounded
  range. The order in `layout` and the gaps in it are the camera's habit, but they come from your clip.
  Someone who has the same clip could see that the two fit.
- If you set the camera's model name yourself, for example a phone app that writes your name there, FootageFix
  can not always tell it from a product. Look at `make` and `model` before you post. You may change these
  two lines, but no others.

What happens with a profile you send: [for maintainers](../dev/camera-profiles.md).
