# Claude Crab

<p align="center"><img src="docs/hero.png" alt="The pixel crab on the taskbar, waving, with a speech bubble" width="760"></p>

A tiny pixel crab that lives in the corner of your Windows taskbar and puts an AI assistant one keypress away.

Press the **Copilot key** (or click the crab), type or say what you need, and the crab answers beside itself or in a small chat window. Simple questions get a quick reply from a fast model. Bigger jobs go to a background agent, which shows up as its own mini crab working next to the main one.

Written in Rust against raw Win32: one small native exe, no Electron and no web view.

---

## Features

**Talking to it**
- **Copilot key / click to summon**: a pill-shaped input box opens next to the crab. Pressing the key again opens the latest reply.
- **Short replies fit beside the crab** and type themselves out live. Longer ones open a compact chat window that doesn't steal focus.
- **Continuous chat that fades**: after 20 idle minutes a fresh thread starts. The old one is passed along only if your next question relates to it.
- **Attach files**: drag them onto the crab, paste them with Ctrl+V, or right-click any file and choose **Ask Claude about this**.
- **Screen awareness**: ask "what's this error?" and it looks at the window you were in.
- **"Hey Claude" wake word**, fully offline (Windows speech engine + local [whisper.cpp](https://github.com/ggerganov/whisper.cpp)).
- **Instant local answers** for time, date, weather, volume, lock and reminders, with no AI round trip.

**Background agents**
- Hard tasks escalate to a stronger model running in the background. Each one is a mini crab wearing a hat for its job (hard hat for code, magnifier for research, pencil for writing).
- Finished results bounce for attention, and can go to your phone over Telegram while you're away.

**Proactive**
- Reminders ("remind me to stretch in 20 min"), calendar nudges with a join link (from a private iCal URL), low-battery and finished-download notices.
- "Tell me when X happens" watchers set up by the agent.
- A **while you were away** summary when you come back.
- Clipboard help: copy an error, code, foreign text or a long block and it offers to explain, fix, translate or summarize.

**Personality**
- A usage bar under the crab. When you hit your limit he checks his watch and shows when it resets.
<p align="center"><img src="docs/gallery.png" alt="The crab's poses and outfits: idle, waving, working, listening, out of usage, coding, music, videos, chatting, gaming, docs, design, December, late night, rainy day" width="860"></p>

- Outfits and props follow what you're doing:

  | You're... | He has |
  |---|---|
  | coding | a coffee mug |
  | gaming | shades |
  | listening to music | headphones |
  | watching videos | popcorn |
  | chatting | a headset |
  | working on documents | a briefcase |
  | designing | a beret |
  | up late | a nightcap |
  | it's December | a Santa hat |

  The agent can change his outfit too.
- Weather moods (umbrella in the rain, snowflakes, shades when it's hot), sweat when the CPU is pegged, and a sleepy face late at night.
- Random thoughts now and then, based on what you're doing.
- Quick animations: he assembles himself at startup, hops when summoned, and the chat window fades up in about 140 ms.

---

## Requirements

- Windows 10 or 11 (x64). The Copilot key is optional; clicking works too.
- [Rust](https://rustup.rs) (stable) to build.
- [OpenClaw](https://github.com/openclaw/openclaw) with a profile named `crab`, running its gateway on loopback. The crab talks to its OpenAI-compatible `/v1/chat/completions` endpoint.
- A Claude subscription or API access configured in OpenClaw (the defaults use Claude Haiku 5.5 for quick replies and Claude Opus 5.5 for background agents).
- *Optional:* whisper.cpp (`whisper-cli.exe` + `ggml-base.en.bin`) for the wake word, Node.js for Telegram handoff.

## Install

```powershell
git clone https://github.com/<you>/claude-crab.git
cd claude-crab
cargo build --release
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

`install.ps1` copies the exe to `%LOCALAPPDATA%\Programs\ClaudeCrab\` and starts it. On first run the crab:
- adds itself to **Startup apps** (Task Manager → Startup apps, where you can turn it off)
- adds **Ask Claude about this** to the right-click menu for files and folders (on Windows 11 it's under *Show more options*)

### Set up OpenClaw

1. Install OpenClaw and create a profile called `crab` (state in `%USERPROFILE%\.openclaw-crab`).
2. Keep the gateway bound to `127.0.0.1`. The crab reads the port and token from `%USERPROFILE%\.openclaw-crab\openclaw.json` at runtime and never stores them.
3. Start the gateway (as a scheduled task, so it runs at logon).

### Optional: the wake word

Put `whisper-cli.exe`, its DLLs and `ggml-base.en.bin` in `%LOCALAPPDATA%\Programs\ClaudeCrab\whisper\`. Then turn on **Listen for "Hey Claude"** from the crab's right-click menu.

## Settings

Right-click the crab for the everyday toggles (wake word, spoken replies, phone handoff). Everything else lives in `HKCU\Software\ClaudeCrab`:

| Value | Type | What it does |
|---|---|---|
| `TelegramChat` | REG_SZ | Telegram chat id for agent results and reminders while you're away |
| `CalendarIcs` | REG_SZ | Private iCal URL (`https://…`) for 5-minute meeting nudges |
| `PhoneOff` | REG_DWORD 1 | Don't send anything to your phone |
| `SpeakReplies` | REG_DWORD 1 | Read replies aloud |
| `WakeWordOff` | REG_DWORD 1 | Turn off "Hey Claude" |
| `ThoughtsOff` | REG_DWORD 1 | No random thoughts |

### Files the agent can use

These are in `%LOCALAPPDATA%\Programs\ClaudeCrab\`:

| Path | Purpose |
|---|---|
| `reminders.tsv` | `due-unix-seconds<TAB>text<TAB>optional https link`, one per line |
| `notify\*.txt` | drop a one-line file and the crab shows it, then deletes it |
| `outfit.txt` | outfit name (`shades`, `coffee`, `headphones`, `popcorn`, `headset`, `briefcase`, `beret`, `santa`, `nightcap`, `plain`, or `auto`), plus an optional duration line like `10m` |

## Privacy and security

- The gateway token is read from the OpenClaw config when needed and never logged or written elsewhere. The usage meter reads your Claude credentials inside a short-lived PowerShell helper, so they never pass through the crab.
- Voice recognition runs entirely on your PC. Audio clips are temporary and deleted.
- A screenshot is only sent to the model when you ask about your screen.
- Text passed to the phone is sent as direct process arguments, never through a shell.

## Project layout

| File | Contents |
|---|---|
| `src/main.rs` | windows, drawing, input, animations, message loop |
| `src/ask.rs` | streaming client for the OpenClaw gateway |
| `src/jobs.rs` | the chat thread and background agents |
| `src/extras.rs` | quick local answers, screen capture, battery and downloads, phone handoff |
| `src/life.rs` | reminders, calendar (ICS), clipboard ideas, outfits, weather moods, thoughts |
| `src/md.rs` | markdown to RTF for the chat window |
| `src/wake.ps1` | the offline "Hey Claude" listener |

Run the tests with `cargo test`. Regenerate the pictures in `docs/` with `claude-taskbar.exe --render gallery.bmp hero.bmp` (then save them as PNG).

---

*Unofficial fan project, not affiliated with or endorsed by Anthropic. "Claude" is a trademark of Anthropic.*
