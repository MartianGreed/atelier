# atelier

**A studio for coding agents.**

Claude Code, Codex, OpenCode, and Pi are all great — and all different. Different subcommands, different flags, different output formats, different ways to pick a model. atelier puts them behind one terminal dashboard: create a session, pick an agent, send a prompt, and watch the response stream in — with the same keybindings, the same plan mode, and the same session history no matter which agent is doing the work.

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
- **Agent up front, model in-session.** The new-session form picks the agent — `claude`, `codex`, `opencode` or `pi` — and each session starts on that CLI's own default model. `/model` changes it without losing the session, and only ever offers models the agent really has: the list comes from `codex debug models`, `opencode models` and `pi --list-models`, fetched in the background when you open a session. claude's CLI can't enumerate its models, so it offers what `claude`'s own picker does: its default, plus the tier aliases `opus` / `fable` / `sonnet` / `haiku`. A session carrying a model its agent no longer lists falls back to that agent's default, with a note.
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

Press `Ctrl+N` for a new session, pick an agent with `←`/`→`, type a prompt, and hit `Enter`. Press `?` anytime for help.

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

**New session** — `Tab`/`Shift+Tab` move between fields · `←`/`→` cycle agent · `Enter` launch · `Esc` cancel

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
| `h` / `s` | jump to agent selection | `p` / `t` | focus prompt / timeline |
| `Ctrl+D`/`Ctrl+U` | scroll timeline | | |

`h` drops you straight into the agent sidebar in normal mode, so `j`/`k` and
`Enter` pick an agent right away. `s` does the same. The sidebar is always
visible — there is nothing to open or close.

> `Ctrl+H` is bound to the same thing, and is the one that also works *while
> typing*, since a plain letter would just be typed. It is the least reliable
> spelling, though: `Ctrl+H` shares a byte with `Backspace` (atelier folds both
> encodings, so that part is handled), but tmux configs such as
> `vim-tmux-navigator` bind `C-h` to pane navigation and never pass it through.
> `h` and `s` work everywhere. To rebind, edit `focus_sidebar`.

**Slash commands** (typed in the composer): `/plan <task>` · `/model` · `/clear`

## Configuration

atelier copies its default config to `~/.atelier/config.yaml` on first run. Anything you omit keeps the built-in value.

```yaml
defaults:
  model: opus            # model a new session starts on; a scalar applies to
                         # the agent whose catalog lists it. Or one per agent:
                         #   model: {claude: opus, codex: gpt-5.6-terra}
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
    auth: login                # login → clear ANTHROPIC_API_KEY so the session
                               # uses your claude.ai login, as the CLI does on
                               # its own; environment → pass keys through
  # codex / opencode / pi take the same bin + args + auth shape

keymap:
  # Modifiers ctrl/alt/shift joined with '+'. Named keys: enter, esc, space,
  # tab, backspace, arrows. Punctuation works directly (?, /, @).
  # A value can be one string or a list of alternatives.
  session:
    send_prompt: "ctrl+enter"
    next_session: ["j", "down"]
```

Run `atelier config check` after editing to validate.

## Security

atelier's security posture is deliberately thin — it orchestrates CLIs you
already trust and adds a few guarantees of its own:

- **No shell, ever.** Agents run via direct `exec` with an argv built by
  atelier; prompt text is passed as a single positional argument and never
  interpreted. Working directories are validated to exist before a turn
  starts.
- **Credential hygiene.** By default atelier clears the backend's auth
  environment variables (`ANTHROPIC_API_KEY` for claude) so a stale key in
  your shell can't silently take over billing; see `auth:` and `unset_env:`
  above to opt out or extend this.
- **Private transcripts.** Session logs can contain anything you or the
  agents read or wrote, so `~/.atelier/` and everything in it is created
  owner-only (`0700` dirs, `0600` files) — and tightened in place on open if
  an older install left it wider.

What atelier deliberately does **not** do: sandbox the agents themselves.
  Each CLI's own permission system (tool approvals, plan mode, etc.) remains
  the boundary for what an agent may touch; atelier never widens it.

## How it works

atelier spawns each agent's own CLI as a subprocess and maps one UX onto all of them — `claude --print`, `codex exec`, `opencode run`, `pi -p` — translating model selection, prompts, and session continuation into each backend's dialect. Streaming stdout is parsed per-backend (Claude and Codex emit structured JSON streams; others are handled generically) and rendered into the shared timeline. State is deliberately simple: one JSON file per session in `~/.atelier/sessions/`, appended live, so your history survives crashes and is trivially inspectable.
