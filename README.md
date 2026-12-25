# SuperSnipping

A light snipping tool for Windows 10 and 11. Select an area and the screenshot is already in the clipboard. It also translates screenshots with AI, watches a pinned area of the screen, draws on snips and records MP4 and GIF. One small exe, no installation.

## Download

Get `SuperSnipping.exe` from the [latest release](https://github.com/Rage911/SuperSnipping/releases/latest), put it in any folder and run it. The program is not signed, so Windows SmartScreen may warn you on the first start: choose **More info**, then **Run anyway**.

## Features

- **Snip to clipboard.** Nothing to confirm: release the mouse button and paste.
- **Translation with AI**, using your own API key: Claude or any OpenAI-compatible service, including local ones such as Ollama. The prompts are yours to edit.
- **Pinned area.** A frame stays on the screen, for example over a chat, and one button translates only what is new in it.
- **Drawing.** Arrow, rectangle, oval, pen and highlighter in any color. All except the highlighter can have a neon glow.
- **Animated drawings.** Lines can draw themselves or flicker; the result is a GIF, copied to the clipboard as soon as it is ready.
- **Screen recording** to MP4 or GIF. You can draw on top of a recording, and arrows can stick to a moving element.
- **Text recognition** that runs on your computer and needs no key.
- **Ten interface languages**, chosen by the Windows language: English, Ukrainian, Russian, German, Spanish, French, Polish, Italian, Portuguese and Chinese.

Shortcuts, start with Windows and automatic saving are off until you turn them on.

## How to use

### Snips

- **New** (`Ctrl+N`): drag over an area. `Enter` takes the full screen, `Esc` or the right mouse button cancels.
- **Snip and translate** (**Translate** in the tray menu): the area you select is translated right away. When a snip is already open, **Translate** translates that snip.
- **Pin area**: the frame stays on the screen. Move it by the tab on top, resize it by the edges. **Unpin** removes the frame and brings the main window back.

### Drawing

- Hold `Shift` for straight lines and even shapes.
- `Ctrl+Z` undoes, `Ctrl+Y` redoes, `Ctrl+C` copies, `Ctrl+S` saves. The clipboard is updated after every change.
- The **GIF** button animates the drawing. The chosen effect is remembered for the next snips; **No animation** turns it off.

### Screen recording

1. Pin an area and press the record button. It shows the format, **GIF** or **MP4**; the arrow next to it changes the format, and the choice is remembered. Press the button again to stop. Sound is not recorded.
2. The recording opens in the main window and is copied to the clipboard as a file as soon as it is ready; the status line shows the progress. `Space` pauses and resumes it, and the slider moves to any point.
3. Draw on top of it if you like. After every change the file is rebuilt and the clipboard is updated.

**Stick** ties an arrow to the moving element under its tip. The dots at the ends of the arrow choose how:

- both dots blue: the whole arrow moves with the element;
- dark dot on the tail, blue dot on the tip: the tail stays in place and the tip follows the element.

Other shapes except the highlighter can stick too. A mark is hidden while its element is out of view. A plain area without any picture or text gives nothing to follow.

GIF recordings are limited to 60 seconds and 10 MB by default. A GIF that is too big is scaled down to fit. Both limits are in the settings, and zero removes them. 10 MB is the size up to which Telegram Desktop plays animations from memory.

### Window, tray and shortcuts

- Closing the window quits the program once its other windows are closed too. To keep it in the tray, clear **Quit the app completely when its window is closed**.
- Click the tray icon to take a snip, right-click it for the menu.
- Shortcuts can be turned on in the settings. By default they are `Win+Shift+A` (snip), `Win+Shift+Z` (snip and translate) and `Win+Shift+X` (translate the pinned area). You can assign others, even `Win+Shift+S`: it then opens SuperSnipping instead of the Windows tool. Shortcuts work only while the program is running.
- To use a language other than the Windows one, exit the program, set it in `config.json`, for example `"language": "de"`, and start the program again. The codes are `en`, `uk`, `ru`, `de`, `es`, `fr`, `pl`, `it`, `pt` and `zh`; `auto` follows Windows.

## Setting up translation

Open the settings, go to the **Translation** tab, choose the service and enter your API key:

- **Claude**: a key from the Claude Console.
- **OpenAI-compatible**: OpenAI, OpenRouter, Gemini, Ollama and others. Enter the address and a model that understands images.

**Check** tests the key for free and loads the list of models.

## Privacy

- A snip leaves your computer only when you ask for a translation or press **Recognize with AI**. It is sent to the service you chose and nowhere else.
- **Copy text** works on your computer with the recognition languages installed in Windows.
- API keys are kept in Windows Credential Manager, never in the settings file.
- Recordings and GIFs made for the clipboard are kept in `%TEMP%\SuperSnipping`. Files older than a day are deleted when the program starts.
- There is no telemetry and no update check.

Settings are stored in `config.json` next to the exe, or in `%APPDATA%\SuperSnipping` if that folder is read-only. If the program crashes, the details go to `error.log` in the same place.

## Building

You need a recent stable Rust and Visual Studio Build Tools with the C++ workload.

```powershell
cargo build --release
```

The program appears at `target\release\SuperSnipping.exe`. Run the tests with `cargo test`.

Licenses of the libraries used are listed in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

## License

[MIT](LICENSE)
