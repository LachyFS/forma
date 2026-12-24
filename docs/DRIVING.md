# Working the desktop app from a script

`supersolid --drive FOLDER` opens the real app on macOS and reads commands
from standard input, one per line. Each is answered on standard output with
one line of JSON. It is a tool for us, so `--help` does not mention it.

```sh
mkdir -p /tmp/session
printf 'wait\nmove 866 20\nlook\nshot start\nquit\n' | supersolid --drive /tmp/session
```

| Option | Meaning |
| --- | --- |
| `--drive FOLDER` | Where pictures go, and names without a folder in a file dialog. |
| `--size 1512x884` | The size of the window in points. |
| `--light` | Starts with the light colour theme. |
| `--open FILE` | Opens a project, as in a normal start. |

The first line of output says that the app is ready and lists the commands.
`help` lists them again. The last answer has `quitting`, after `quit` as after
cmd-Q. An app that hears nothing for five minutes ends.

## What is real

Every input is a macOS event handed to the window's own view: presses, moves,
scrolls, pinches and keys go through GPUI's reading of the event, hit testing,
focus and shortcuts, the menu bar and the app's own handlers, in that order.
No command calls a function of the app. The driver asks the app one thing
only, for `wait`: whether the kernel, an animation or a file is still at work.

- A click holds the button for a moment, a double click has two of them, and
  text is typed key by key.
- `drag` moves the pointer in steps at 120 Hz, each at another place between
  two refreshes. `press`, `move` and `release` make a drag of your own.
- Keys are taken as a plain Latin keyboard gives them, in the layout of the
  person at the Mac. An input method for another script plays no part.
- Settings, themes and the last session of the person who uses the Mac are not
  read or changed. A driven run keeps its settings in `FOLDER/preferences`.

A person gets a file dialog from macOS, outside the app. Here the app asks for
one in the same place, and `dialog PATH` or `dialog cancel` answers it, before
or after it opens. An answer that a panel would refuse, such as a folder that
does not exist, leaves the dialog open and says why. The window still takes
input while one is open, as it does on the Mac, where GPUI's panels float.

A question such as the one about unsaved changes is the Mac's own box too. A
stand-in with the same words, buttons and keys is drawn inside the window, and
`alert_open` in the answers says so. Its looks are not the app's.

`menu` lists the menu bar as macOS has it, and `menu File > Save` chooses an
item.

## What is not

The window is never shown and never becomes the active one, so it does not
cover the work of the person at the Mac or take the keyboard from it. macOS
stops the display link of such a window, blocks its drawables and reports no
presentation times. So the refreshes are a virtual clock of 120 Hz and the
finished frames go into textures of our own. The first line of output says so.

`ms` in an answer counts from the event to the first refresh of that clock at
which the finished frame could be shown, and `late` means that it missed the
second refresh after the event. Everything up to there is measured: the event,
the app, the layout, the 3D view and the GPU work of the interface. The Mac's
own compositor is not part of it and can add up to one refresh on a screen.

| Field | Meaning |
| --- | --- |
| `ms` | To the frame with the result. `null` if nothing changed. |
| `first_change_ms` | To the first frame that reacted, if the 3D view followed later. |
| `late`, `late_by_frames` | Whether the result came after the second refresh, and by how many. |
| `frozen_ms` | The longest time without a new frame, if it was long. |
| `busy` | What is still going on. `wait` waits for it. |

For the inputs of a drag the answer gives the median, the slowest and how many
were late.

## `look`

GPUI 0.3 can describe a window to a screen reader, but the app gives it no
roles or labels yet, so there is nothing to ask. `look` reads the frame that
was drawn instead: the glyphs with their characters, the icons with their
names, the boxes and the pictures, each with its place, its colour and what
covers it. So it tells what a person can read and not what the app believes.

- `x` and `y` are the place to click, `w` and `h` the size of the control.
- `enabled: false` is told from the ink, which the app fades for a control
  that does nothing at the moment. Secondary text can be as faint.
- `highlighted` is the accent colour, `cut_off` is text that is not whole, and
  `behind` is what an open dialog shades.
- An icon has the name of its file. Rest the pointer on it with `move`, and
  `look` waits for the tooltip and tells its text.
- The 3D view is a picture without words. Take a `shot` to see it.

`look WORDS` keeps the items with these words in their text or icon.

## Where it lives

`crates/supersolid-app/src/drive/` has the commands, the native events, the
measuring (`watch.rs`) and the reading (`look.rs`).
`vendor/gpui_platform_apple/src/driven.rs` keeps the frames and what is painted
in them. Both do nothing in a normal run.

A new file dialog has to go through `crate::platform`, or `dialog` cannot
answer it.
