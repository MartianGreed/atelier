# atelier

**A studio for coding agents.**

Claude Code, Codex, OpenCode, and Pi are all great — and all different. Different subcommands, different flags, different output formats, different ways to pick a model. atelier puts them behind one terminal dashboard: create a session, pick a model, send a prompt, and watch the response stream in — with the same keybindings, the same plan mode, and the same session history no matter which agent is doing the work.

<!-- TODO: replace with a real screenshot or demo GIF -->
```
┌ atelier ──────────────────────────────────────────────────────────────────┐
│  Good afternoon, Valentin                                            (VD) │
│  2 running · 3 projects · 148k tokens                                     │
├──────────────┬────────────────────────────────────────────────────────────┤
│ sessions     │  ▍fix flaky auth test          claude · sonnet · running   │
│              │                                                            │
│ ▸ api-gw     │  I found the race in `token_refresh`: the test stubs the   │
│   auth-fix ● │  clock after the client is constructed, so the first…      │
│   docs       │                                                            │
│ ▸ webapp     │  ```rust                                                   │
│   sidebar    │  let clock = MockClock::new();                             │
│              │  ```                                                       │
│              ├────────────────────────────────────────────────────────────┤
│              │  › run the test 20 times to confirm_                       │
└──────────────┴─────────────────────────────────── Enter send · ? help ────┘
```

## Features

- **One interface, four backends.** Drives `claude`, `codex`, `opencode`, and `pi` as subprocesses, normalizing each CLI's flags and parsing each one's streaming output format — you never touch their argv differences.
- **Sessions that persist.** Every session is a JSON file in `~/.atelier/sessions/`, appended live as the agent streams. Create sub-sessions (`a`), delete (`d`), clear (`c` or `/clear`), and jump between sessions in a searchable, alphabetically sorted sidebar.
- **Streaming markdown timeline.** Agent output renders as formatted markdown as it arrives, with a composer that supports attachments and an inspector pane (`I`) for the raw details.
- **Plan mode.** Toggle with `Shift+Tab` or type `/plan <task>` — atelier prepends a backend-agnostic planning prompt so any agent produces a decision-complete plan before touching code, in a comparable format across backends.
- **Switch models mid-session.** `/model` changes the model without losing the session. The picker ships with Claude Fable 5 (`fable`), Claude Opus 4.8 (`opus`), Claude Sonnet 5 (`sonnet`), Claude Haiku 4.5 (`haiku`), plus `codex`, `opencode`, and `pi` (Pi's model list is fetched live from `pi --list-models`).
- **Cancellation that actually cancels.** `Esc` twice to cancel, `Ctrl+X` to stop, `Space` to pause. atelier signals the agent's entire process group and escalates to SIGKILL if needed — no orphaned Node processes left burning tokens.
- **Everything is rebindable.** All keybindings live in a YAML config, scoped per screen.

## Requirements

- **Rust 1.85+** to build.
- **At least one agent CLI** installed and authenticated on your `PATH`: [Claude Code](https://claude.com/claude-code) (`claude`), Codex (`codex`), OpenCode (`opencode`), or Pi (`pi`). atelier orchestrates them; it doesn't replace their logins.
- A terminal of at least **120×40** (configurable).

## Install

```sh
git clone https://github.com/MartianGreed/atelier
cd atelier
cargo install --path .
```

Then check which agents atelier can see:

```sh
$ atelier agents
✓  claude      2.1.7 (Claude Code)
✗  codex       not found
✓  opencode    1.0.4
✗  pi          not found
```

And launch the studio:

```sh
atelier
```

Press `Ctrl+N` for a new session, pick a model with `←`/`→`, type a prompt, and hit `Enter`. Press `?` anytime for help.

## CLI reference

| Command | What it does |
| --- | --- |
| `atelier` | Launch the TUI dashboard |
| `atelier agents [names…]` | Probe installed agent CLIs (default: `claude codex opencode pi`) |
| `atelier config path` | Print the resolved config path |
| `atelier config check` | Validate the YAML config; report parsed keybindings per scope |
| `atelier state check` | Inspect `~/.atelier`, clean demo data, report project/session counts |

## Keybindings

Defaults shown; every binding is rebindable (see [Configuration](#configuration)).

**Global** — `Ctrl+N` new session · `Ctrl+C` / `q` quit · `?` help

**Dashboard** — `j`/`k` or arrows navigate · `Enter` open · `n` new session

**New session** — `Tab`/`Shift+Tab` move between fields · `←`/`→` cycle model · `Enter` launch · `Esc` cancel

**Session**

| Key | Action | Key | Action |
| --- | --- | --- | --- |
| `i` | insert (type a prompt) | `Enter` | send prompt |
| `Ctrl+J` | insert newline in prompt | | |
| `Shift+Tab` | toggle build/plan mode | `Esc` `Esc` | cancel active request |
| `Space` | pause agent | `Ctrl+X` | stop agent |
| `a` | create sub-session | `d` | delete session |
| `c` | clear session | `/` | search sessions |
| `j`/`k` | next/prev session | `I` | toggle inspector |
| `p` / `t` / `s` | focus prompt / timeline / sidebar | `Ctrl+D`/`Ctrl+U` | scroll timeline |

**Slash commands** (typed in the composer): `/plan <task>` · `/model` · `/clear`

## Configuration

atelier copies its default config to `~/.atelier/config.yaml` on first run. Anything you omit keeps the built-in value.

```yaml
defaults:
  model: opus            # tier alias (fable/opus/sonnet/haiku) or any picker id
  project_dir: ~/code    # where the new-session form starts browsing
  user:
    display_name: ""     # dashboard greeting; blank → $USER capitalized
    initials: ""         # avatar chip; blank → derived from display_name

terminal:
  min_cols: 120
  min_rows: 40
  fps: 30

agents:
  default: claude              # agent preselected for new sessions
  cancel_double_press_ms: 200  # window for the double-Esc cancel
  claude:
    bin: claude                # override the binary or add extra args
    args: []
  # codex / opencode / pi take the same bin + args shape

keymap:
  # Modifiers ctrl/alt/shift joined with '+'. Named keys: enter, esc, space,
  # tab, backspace, arrows. Punctuation works directly (?, /, @).
  # A value can be one string or a list of alternatives.
  session:
    send_prompt: "ctrl+enter"
    next_session: ["j", "down"]
```

Run `atelier config check` after editing to validate.

## How it works

atelier spawns each agent's own CLI as a subprocess and maps one UX onto all of them — `claude --print`, `codex exec`, `opencode run`, `pi -p` — translating model selection, prompts, and session continuation into each backend's dialect. Streaming stdout is parsed per-backend (Claude and Codex emit structured JSON streams; others are handled generically) and rendered into the shared timeline. State is deliberately simple: one JSON file per session in `~/.atelier/sessions/`, appended live, so your history survives crashes and is trivially inspectable.
