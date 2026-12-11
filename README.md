# cdm

Browse registered directories as one merged tree — type to filter, enter to cd.

## Install

Arch Linux (AUR, prebuilt binary):

```sh
yay -S cdm-bin        # or: paru -S cdm-bin
```

Prebuilt binary from [GitHub Releases](https://github.com/qxb3/cdm/releases)
(size-optimized and stripped):

```sh
tar -xJf cdm-<version>-x86_64.tar.xz
install -Dm755 cdm ~/.local/bin/cdm
```

From source:

```sh
cargo install --path .
```

Then load the shell function so bare `cdm` actually cds (see
[Shell integration](#shell-integration)). Without it, `cdm` prints the path:
`` cd $(cdm) ``.

## Usage

```sh
cdm add ~/Dev -d 2                 # ~/Dev + 2 levels below it
cdm add ~/.config                  # depth 1 (default): dir + its children
cdm add ~/Dev/projects/cdm -d 1
cdm                                # browse, type to filter, enter to cd
```

Depth = levels below the directory (`-d 0` = the directory alone).
Overlapping roots merge into one tree — a deeper root extends a shallower
one's subtree, and nothing is ever listed twice:

```
~/Dev                    (depth 1)
├── projects
│   └── cdm              (depth 1: src is reachable through this root)
│       └── src
└── tests
```

Hidden directories and `node_modules`/`target`/`__pycache__` below a root are
skipped; symlinked subdirectories aren't followed. Each launch re-scans, so
there's no cache to go stale.

| Command | What it does |
| --- | --- |
| `cdm list [--flat\|--roots]` | Merged tree, one path per line, or raw roots |
| `cdm remove <dir>…` | Unregister a root |
| `cdm prune` | Drop roots (and stats) for deleted directories |
| `cdm stats` | Directories ranked by pick frequency |
| `cdm config` | `config.yaml` path + effective values |
| `cdm edit` | Open `paths.json` in `$VISUAL`/`$EDITOR` |
| `cdm find <query>` | Best fuzzy match, for scripts |
| `cdm pick [query]` | Picker, optionally pre-filtered |
| `cdm init <bash\|zsh\|fish>` | Shell function that cds for you |

### Picker

Type to filter — basename-first, so `tarp` finds `tarpi` only (letters
scattered across ancestor paths don't count); queries with `/`
(`projects/cdm`) match the path. Selection lands on the best-scoring match;
with `search_location: top` results also sort by score, bubbling the best
match to the top of the tree just under the prompt (bottom keeps tree order).
Every pick is counted (see `stats.json` below): frequent directories rank
first when browsing and get a score bonus while searching. Keys:
`↑`/`↓` move, `←`/`→` fold/unfold, `PgUp`/`PgDn`/`Home`/`End` jump,
`Enter` cd, `Esc`/`Ctrl-C` cancel (exit 130). With no terminal attached,
bare `cdm` lists paths one per line instead of drawing a UI.

## Shell integration

The picker draws to stderr and prints only the chosen path to stdout, so
`` cd $(cdm) `` works. Cancel-safe version (Esc stays put instead of going
home) — bare `cdm` picks and cds, arguments still run the binary:

```sh
eval "$(cdm init bash)"        # bash / zsh
cdm init fish | source         # fish
```

## Config

All files live in `$XDG_CONFIG_HOME/cdm/` (default `~/.config/cdm/`).
Writes are atomic. A malformed `paths.json` is an error and left untouched
(fix with `cdm edit`); a malformed `stats.json`/`config.yaml` only warns
and falls back to empty/defaults.

`paths.json` — registered roots:

```json
{ "version": 1, "roots": [ { "path": "/home/you/Dev", "depth": 2 } ] }
```

`stats.json` — pick counts per path (`count` + `last_used` timestamp),
written on every pick. Delete it to reset ranking.

`config.yaml` — UI preferences (all optional):

```yaml
expand_behavior: expand_all_the_time # expand_once_search | expand_current_only
margin: 0                            # extra horizontal margin, in cells
search_location: top                 # or bottom
```

- `expand_behavior`: `expand_all_the_time` = always expanded (manual folds
  apply). `expand_once_search` = collapsed to roots while the input is
  empty, expands when typing, collapses when cleared.
  `expand_current_only` = only the selected row and its ancestors expand.
- `margin`: extra cells beyond the built-in 2-cell padding.
- `search_location`: `bottom` puts the prompt below the tree, with a blank
  line above the status line. (`search_loc` accepted as an alias.)

## Development

```sh
cargo test
cargo build --release   # size-optimized, stripped, fat LTO (see Cargo.toml)
```
