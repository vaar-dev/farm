# farm

An AI orchestrator: a board of work items, each run by its own Claude session in
its own workspace.

Starting a task:

1. creates `~/.farm/workspaces/<id>-<title>/`
2. opens a Rex session named `farm <id>: <title>`
3. clones the task's repositories there with `jj git clone`, in whichever hash
   format each remote uses (SHA-1 or SHA-256)
4. runs Claude with the task as its first prompt

Everything after step 2 happens inside the Rex session, so quitting farm doesn't
interrupt it, and clone progress and SSH prompts are visible there.

## Setup

Needs `rex`, `claude`, `git`, a `jj` whose `git clone` has `--object-hash`, and
Rust 1.100 or newer to build.

```sh
cargo install --path .
farm repo add git@github.com:me/app.git
farm
```

Press `n` to add a task and `s` to start it. `farm help` lists the equivalent
commands, such as `farm add "Fix login" -r app -m "Details"`.

**Folder trust.** Claude asks whether to trust each new workspace before it
reads the prompt, even inside a folder you already trust. The task stays at
`starting` until that's answered in Rex.

**Opening sessions.** Enter switches Rex.app to the task's session. That needs
Remote Control (Rex Settings, General). Without it, pick the session in Rex.

## Status

| Status | Meaning |
| --- | --- |
| `todo`, `done` | not started, finished |
| `cloning`, `starting` | workspace being prepared, Claude launching |
| `working` | Claude is busy |
| `needs you` | permission prompt or question |
| `your turn` | Claude finished its turn |
| `stopped` | session closed; `s` resumes the same conversation |
| `failed` | setup failed; `s` retries |

Statuses come from hooks passed to Claude with `--settings`, on top of your own
settings. Claude reports no event when you interrupt a turn, so `working` can
linger until it next goes idle.

## Files

`~/.farm` (or `$FARM_HOME`) holds `config.pkl`, `repos.json`, `tasks/`, and
`workspaces/`.

`config.pkl` is written in [Pkl](https://pkl-lang.org):

```pkl
amends "FarmConfig.pkl"

workspaces { dir = "~/code/farm" }
claude { args { "--permission-mode"; "auto" } }
```

Farm keeps the schema, `FarmConfig.pkl`, beside it and replaces any changes made
there. Farm evaluates Pkl itself, so the `pkl` command isn't needed. Network
imports aren't supported.

With one repository Claude starts inside it, so its CLAUDE.md and settings load.
With several it starts in the workspace directory above them.

Removing a task deletes its workspace. Farm first lists unpushed jj changes and
stray files, and won't delete them without confirmation. Files ignored by
`.gitignore` aren't counted.

## Cleaning up

Done tasks keep their workspaces until removed. Once a task has been done for
more than 14 days, the board's header and `farm ls` say so. Farm never removes
them on its own. To remove them, press `C` on the board or run `farm clean`.
Tasks with unpushed changes or stray files are kept.

`farm clean -n` lists what would go, and `--days N` overrides the age. To
change the default:

```pkl
cleanup { days = 30 }
```

Tasks marked done before farm recorded finish times count from their last
activity.
