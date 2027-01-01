# Studio

Record a screen or window, smooth the pointer and edit the result into a short
demo. Add a voice-over, captions and zooms, or import an existing video.
Studio is a Wayland app built with [enzUI](https://github.com/enz1m/enzui).

![A walkthrough with zooms on the timeline](docs/screenshots/editor.png)

## Make a demo

1. Choose **Record**, select the sound and camera inputs you want and choose
   what to share in the desktop picker. Available sources depend on your desktop.
2. On enzimOS, allow pointer movement and clicks for automatic zooms based on
   clicks. On GNOME and other desktops, place zooms by hand. Studio can also
   suggest zooms from changes in the picture.
3. Reopen Studio to pause or stop. On enzimOS, click the red dot in Control
   Center to finish. If your desktop grants global shortcuts, use Super+Shift+R
   to stop or Super+Shift+P to pause.
4. Play the recording and check the suggested edits. Choose **Motion → Original
   timing** to restore the original pace. Press **Z** to add a zoom and drag
   the frame over the part you want to show.
5. Choose **Export** and select MP4, WebM, GIF or ProRes. Watch the exported
   video before sharing it.

## Privacy

**Videos/Studio** is the default library and export location. Studio uses the
user data directory if Videos is unavailable. You can override the library,
and a Studio project opened directly is edited in its own folder.

A project keeps the original recording, including anything you cover or cut,
and may retain timestamped pointer movements, clicks and scrolls.
Share the exported video instead of the project folder. Exporting an untouched
import at original quality copies all its tracks and metadata unchanged.

With the local enzimOS AI service, **Find private data** suggests covers for
email addresses and long numbers. It can miss something, including passwords
and names. Review the suggestions and add covers by hand where needed.
Automatic transcription also uses the local service. You can enter captions
or load an SRT or VTT file without it.

## Editing

The strip below the picture holds the parts of the recording, below them the
zooms and the texts. Click one to change it on the right, drag it to move it and
drag its ends to make it longer or shorter.

- **Look**: shape of the video, background, space, corners and shadow.
  Save a look to use it again.
- **Pointer**: size, smoothing, a ring or a sound on clicks.
- **Motion**: shortened pauses, faster typing, zooms, pointer motion blur.
- **Text**: texts, opening and end titles, arrows, spotlights, blurred places, 2× magnifiers,
  and captions. Use **Type or paste captions** for lines such as
  `0:01 - 0:04 Welcome`, or **Open SRT or VTT** for a timed file.
  Times follow the edited video. Check the list and choose **Apply caption list**
  to replace the current captions. Undo restores them. Only automatic
  transcription needs a microphone recording and speech recognition.
- **Audio**: project mix, voice-over and loudness. Select a video part in the top row of the timeline to adjust its volume and fades.
- **Camera**: where you are seen, and how large.

For a phone video, automatic zoom and **Follow pointer** can fit a whole
pane when Studio detects a divider. Use a fixed point to frame a smaller area.

For a single row, choose a blur box, use **Fit to one line**, then position
it over the text. Review the entire interval before sharing. A magnifier
against a window edge keeps that edge visible.

For a looping GIF or video, turn on **Pointer → Return to start for loops**.
During the last fraction of a second the pointer and camera glide back to their
opening positions. The screen content itself still needs to match for a seamless loop.

To show a shortcut, click the time ruler where it should appear. Choose
**Text → Add key badge** and type the label, for example `Super+K`. Drag
the badge in the picture to position it. Drag its strip below the picture
to move it in time, or either end to change how long it stays.

To cut something out, put the line before it and choose **Split**, do the same
after it, then select the part and press Delete.

After captioning a microphone recording, pause to see **Shorten quiet pauses**
when a quiet gap between lines lasts at least a second. It trims the picture and
sound together and keeps about 0.2 seconds on each side. Undo restores all the
gaps at once. Check the joins before exporting.

With captions, use the scissors beside a line to cut the whole sentence.
For one word, pause on it and choose **Cut word** above the lines. Studio
estimates the timing and looks for a quiet spot on either side. Play back
the join and use Undo if you hear a clipped syllable.

When paused, **Cut “um”, “uh” and “uhm”** removes all those words found
in the captions, along with their audio and video. Undo restores the whole
batch. Use this only for English narration where these are hesitations.

## Keys

| Key | |
| --- | --- |
| Space | Play or pause |
| Left, Right | One picture back or on; with Shift one second |
| Home, End | Beginning, end |
| Up, Down | Previous or next part, zoom or text |
| Alt+Left, Alt+Right | Move what is selected; with Shift only its end |
| +, − | Enlarge the timeline or show more of it; also Ctrl and the wheel |
| S, C, Z, T | Split, mark a click, add a zoom, add a text |
| Delete | Remove what is selected |
| Ctrl+Z, Ctrl+Shift+Z | Undo, redo |

## Your recordings

Studio saves edits separately from the original recording. Use Undo to take back an edit.

If a graphics reset interrupts capture, Studio tries to reopen the library
and tells you whether it recovered the take. If the app closed, reopen it. Studio rebuilds the index
from the pictures that reached disk. The last unwritten moments can be lost.
If space runs low, Studio tries to stop early to leave room for the index.
After a disk error, free space for a copy of the largest media file and reopen
the library. Keep the original recording folder intact during recovery.

If an export is interrupted, reopen Studio and choose **Export again**.

## Building

Use the Rust toolchain in `rust-toolchain.toml`, Clang, Wayland, PipeWire,
GStreamer development files and a Vulkan driver. For capture and export,
install the GStreamer base, good, bad, ugly, libav and PipeWire plugins
and a desktop portal with ScreenCast support.

```sh
cargo build --locked --release
target/release/enzim-studio
```

The [Flatpak manifest](packaging/flatpak/dev.enzim.Studio.json) builds an
additional PipeWire plugin for cursor metadata. The enzimOS packaging tool
substitutes the source commit and downloads the matching dependency bundle
before building offline.

Studio is distributed under the [MIT license](LICENSE).
See [third-party notices](THIRD-PARTY.md) for bundled assets and components.

## Community

Questions, ideas or something to show? Join the [enzimOS forum](https://forum.enzim.dev).
