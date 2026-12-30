# SuperSnipping

A light snipping tool for Windows 10 and 11. Select an area and the screenshot is already in the clipboard. It also translates screenshots (offline or with AI), gives a live translation of a part of the screen such as a game chat, lets you draw on snips, and records MP4 and GIF. One small exe, no installation.

![The main window: a snip with a neon arrow and an oval drawn on it](docs/main.png)

## Download

Get `SuperSnipping.exe` from the [latest release](https://github.com/Rage911/SuperSnipping/releases/latest) and run it. The program is not signed, so Windows SmartScreen may warn you on the first start: choose **More info**, then **Run anyway**.

The program keeps its settings and translation models next to itself. If you start it among other files, for example in Downloads, it offers to create a `SuperSnipping` folder there and move into it. To remove the program, exit it and delete that folder. If you chose not to move it, delete `SuperSnipping.exe`, `config.json` and the `models` folder instead. If you turned on **Start with Windows** or saved an API key, turn it off and clear the key in the settings first.

## Screenshots

Live translation over a chat. The messages are in Spanish, German, Russian and Chinese; each one is translated by itself, and the names stay as they are:

![A chat in four languages turns into English, and new messages are translated as they arrive](docs/live.gif)

The same in the window of the pinned area, with the original left as it is:

![A frame around a chat in four languages and a window with the same chat in English](docs/live.png)

Translation right on the snip:

![A notice in Chinese and the main window, where the same notice is in English](docs/inplace.png)

Translation in a separate window:

![A notice in Chinese and the translation window beside it](docs/translate.png)

A pinned area without live translation: each press of **Translate** adds only the new messages.

![A frame around a chat and a window with the translated messages](docs/area.png)

An animated drawing, saved by the app as a GIF:

![An arrow and an oval draw themselves on a chart and flicker](docs/animated.gif)

On a recording, an arrow can stick to a moving element. Here the tail stays in place and the tip follows the bee:

![A neon arrow keeps pointing at a flying bee](docs/following.gif)

<details>
<summary>Translation settings</summary>

![The translation tab of the settings](docs/settings.png)

</details>

## Features

- **Snip to clipboard.** Nothing to confirm: release the mouse button and paste. A snip can wait a few seconds, long enough to open a menu that would otherwise close.
- **Offline translation** between ten languages. No key and no account: the model for a language is downloaded once, and after that the text never leaves your computer.
- **Mixed languages.** A snip or a chat can switch between languages, even within a line, for example Chinese with English words: every paragraph is translated from its own language.
- **Live translation** of an area of the screen, for example a game chat. It works offline, notices new messages by itself and handles several languages at once. The translation is shown in a window beside the original or lies right over it.
- **Translation right on the snip**: the text in the picture is replaced, so you can paste the translated picture.
- **Translation with AI**, using your own API key: Claude, OpenRouter or any OpenAI-compatible service, including local ones such as LM Studio and Ollama. Text-only models work too. The prompts are yours to edit.
- **Pinned area.** A frame stays on the screen, and one button translates only what is new in it.
- **Drawing.** Arrow, rectangle, oval, pen and highlighter in any color. All except the highlighter can have a neon glow.
- **Animated drawings.** Lines can draw themselves or flicker; the result is a GIF, copied to the clipboard as soon as it is ready.
- **Screen recording** to MP4 or GIF. You can draw on top of a recording, and arrows can stick to a moving element.
- **Text recognition** that runs on your computer and needs no key.
- **Ten interface languages**, chosen by the Windows language: English, Ukrainian, Russian, German, Spanish, French, Polish, Italian, Portuguese and Chinese.

Shortcuts, start with Windows and automatic saving are off until you turn them on.

## How to use

### Snips

- **New snip** (`Ctrl+N`): drag over an area. `Enter` takes the full screen, `Esc` or the right mouse button cancels.
- **Snip after a delay**: the arrow beside **New snip** offers 3, 5 or 10 seconds. The main window hides and a small countdown appears in the corner of the screen. Meanwhile open the menu or tooltip you want to catch: when the time is up, the screen freezes with it still open, and you select an area as usual. Click the countdown to cancel.
- **Snip and translate**: the area you select is translated right away. The arrow beside the button chooses where, and the choice is remembered:
  - **Right on the snip**: the translation replaces the text in the picture. Best for menus, tables and other complex layouts, because every phrase stays in its place.
  - **As text in a separate window**: best for long texts and for copying the translation.
  - **Both** (the default).
- **Translation** belongs to the snip that is open now. Press it to translate the snip in the same way, press it again to bring the original back. A new choice in the menu of the arrow changes the open translation at once. **New snip** never translates by itself.
- The window with the text opens beside the snip and goes together with it: a language chosen there changes the translation on the snip too, and the next snip replaces or closes it. To have the window open where you last left it, and in the same size, turn on **Open the translation window where I left it** in the settings.
- The translation on the snip is made offline, or through MyMemory if you chose it as the service. With an AI service only the window with the text uses it.
- **Pin area**: the frame stays on the screen, and the window of the area takes the place of the main one. With a snip open, the button has a menu: select an area, or pin the place where that snip was taken. Move the frame by the tab on top, resize it by the edges. **Unpin** removes the frame and brings the main window back.
- Snips are saved as lossless WebP, PNG or JPEG. The format for new files and the quality of JPEG are in the settings; **Save as** offers all three each time.
- To keep the main window above the others, turn on **Keep the main window on top of other windows** in the settings.

### Live translation

1. Press **Pin area** and drag over the text you want to follow, for example a game chat.
2. Press **Live translation** in the window that opens. The program follows the area and translates new text by itself, usually in less than a second. The button stays pressed: the next area you pin is translated at once. Press it again to stop.
3. The menu beside the button chooses where the translation goes: **In this window, next to the original** (the default) or **Right over the original**. The choice is remembered.

When the translation lies over the original, the frame and the window hide about a second after the mouse leaves them and come back when you point at the area again. While you record, the red frame stays. Clicks go through the translation to the program below.

The camera button in the window of the area copies it with the translation, and recordings of the area include the translation too. Ordinary snips and other recording or streaming programs show the original.

Good to know:

- Run the game in a window or in borderless mode. In exclusive full screen the translation may stay hidden.
- Showing the translation over the original needs Windows 10 version 2004 or later.
- Text is read by Windows, so only the languages added to Windows are recognized. Text on a dark, even background is read best; outlined letters over bright scenery are often misread.
- It always uses the offline models and never an online service.
- The program only looks at the screen. It does not touch the game or its memory, but check the rules of your game if you are not sure that such tools are allowed.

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

### Updates

Once a day, when it starts, the program checks whether a new version is out and asks before installing it. If you agree, it downloads the file from this repository, compares its checksum with the one GitHub gives, replaces itself and starts again; the settings and models stay. If you do not, tick **Do not remind me until the next version** and it will stay quiet. To turn the check off, clear **Once a day, when the app starts, check for a new version** in the settings.

If something is open at that moment, for example a snip, the program does not interrupt: the new version opens the next time you start it.

You can also update by hand: exit the program first (right-click the tray icon, **Exit**), then start the new file in the folder where `SuperSnipping` was created, and it offers to replace the older version inside.

### Window, tray and shortcuts

- Closing the window quits the program once its other windows are closed too. To keep it in the tray, clear **Quit the app completely when its window is closed**.
- Click the tray icon to take a snip, right-click it for the menu.
- Shortcuts can be turned on in the settings. By default they are `Win+Shift+A` (snip), `Win+Shift+Z` (snip and translate) and `Win+Shift+X` (translate the pinned area). You can assign others, even `Win+Shift+S`: it then opens SuperSnipping instead of the Windows tool. Shortcuts work only while the program is running.
- To use a language other than the Windows one, exit the program, set it in `config.json`, for example `"language": "de"`, and start the program again. The codes are `en`, `uk`, `ru`, `de`, `es`, `fr`, `pl`, `it`, `pt` and `zh`; `auto` follows Windows.

## Setting up translation

Nothing needs to be set up: the first translation downloads the offline model it needs (13 to 35 MB for each language) and works without the internet from then on. Languages: English, Ukrainian, Russian, German, Spanish, French, Italian, Polish, Portuguese and Chinese. A pair without English goes through English, so it needs two models. Everyday text comes out well; slang, names and long sentences are better left to an AI service.

Offline translation needs a processor with AVX2: most Intel Core since 2013 and AMD Ryzen have it, many Celeron, Pentium and Atom models do not. On others choose another service. Live translation does not work there, and translation right on the snip works only through MyMemory.

If you would rather confirm each download, clear **Download translation models without asking** in the settings. The same page shows the downloaded models and deletes them.

Other services are chosen in the settings, on the **Translation** tab, or in the menu of the translation window:

- **MyMemory**: a free online service that needs no key, up to 5000 characters a day.
- **Claude**: a key from the Claude Console.
- **OpenRouter**: a key and the name of a model; the address is filled in.
- **LM Studio**: a model on your own computer. Start the server in LM Studio; no key is needed.
- **OpenAI-compatible**: OpenAI, Gemini, Ollama and others. Enter the address, the key and the model.

**Check** asks the chosen model to read a number from a small picture, so you see at once whether it works and whether it can see pictures. If it cannot, choose **Read by Windows** under **Text on the snip**: Windows then recognizes the text and the model gets only the text. For a paid service the check costs a fraction of a cent.

Offline translation, MyMemory and text-only models depend on the text recognition built into Windows, which knows only the languages installed there. To add one, open the menu with the text language in the translation window and choose **Add a language to Windows**.

## Privacy

- With offline translation nothing leaves your computer. The models are downloaded from this repository.
- Live translation always works offline.
- With any other service, a snip or its text is sent only when you ask for a translation, press **Recognize with AI**, use **Snip and translate** or change the language while a translation is open, to the service you chose and nowhere else. MyMemory may store the text it receives.
- **Copy text** works on your computer with the recognition languages installed in Windows.
- API keys are kept in Windows Credential Manager, never in the settings file.
- Recordings and GIFs made for the clipboard are kept in `%TEMP%\SuperSnipping`. Files older than a day are deleted when the program starts.
- There is no telemetry. The check for a new version only asks GitHub for the latest release; nothing about you or your snips is sent, and you can turn it off.

Settings are stored in `config.json` next to the exe, translation models in the `models` folder beside it, or in `%APPDATA%\SuperSnipping` if that folder is read-only. If the program crashes, the details go to `error.log` in the same place.

## Building

You need a recent stable Rust and Visual Studio Build Tools with the C++ workload.

```powershell
cargo build --release
```

The program appears at `target\release\SuperSnipping.exe`. Run the tests with `cargo test`.

Offline translation uses the [Firefox Translations](https://github.com/mozilla/translations) models and the [fxtranslate](https://crates.io/crates/fxtranslate) engine, both under the Mozilla Public License 2.0. The engine is in `third_party/fxtranslate` with small changes listed in its `CHANGES.md`.

Licenses of the libraries used are listed in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

## License

[MIT](LICENSE)
