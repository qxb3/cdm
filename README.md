# cdm

A tiny directory picker. Register directories with a depth, then browse
**all of them as one merged tree**, type to filter, and jump.

It's the successor to a bash one-liner that hardcoded
`find ~/Dev -maxdepth 2` plus a pile of `custom_paths` in the script, and
piped the flat result into fzf. `cdm` keeps the good part (type to filter,
enter to cd) and replaces the hardcoded list with a config file: overlapping
roots merge into a single tree instead of listing the same directory twice.

## Install

Prebuilt binary (size-optimized, stripped — about 850 KB, 350 KB compressed)
from [GitHub Releases](https://github.com/qxb3/cdm/releases):

```sh
tar -xJf cdm-<version>-x86_64.tar.xz
install -Dm755 cdm ~/.local/bin/cdm
```

Arch Linux: `yay -S cdm-bin` (same prebuilt binary, packaged for Arch).

Or build it yourself:

```sh
cargo install --path .          # or: cargo build --release → target/release/cdm
```

Then wire up your shell so it actually *changes directory* (see
[Shell integration](#shell-integration)). Without it, `cdm` just prints the
path, which is still handy: `` cd $(cdm) ``.

## Usage

```sh
cdm add ~/Dev -d 2        # ~/Dev, its children, and grandchildren
cdm add ~/.config         # depth 1 (the default): ~/.config + its children
cdm add ~/Dev/projects/cdm -d 1
cdm                       # browse the merged tree, type to filter, enter to cd
```

Depth means "levels below the directory": `-d 0` registers the directory
alone, `-d 1` adds its immediate subdirectories, `-d 2` one more level, etc.

Adding a directory that's already inside another root is fine — the tree
merges it, and the deeper root extends the subtree beyond the shallower
root's depth. With `~/Dev` at depth 1 and `~/Dev/projects/cdm` at depth 1,
`cdm list` shows one tree, and `cdm/src` is reachable even though it is two
levels below `~/Dev`:

```
~/Dev
├── projects
│   └── cdm
│       └── src
└── tests
```

(In the picker, the status line notes `root, depth N` next to entries you
registered explicitly.)

Hidden directories (`.git`, `.cache`, …) and `node_modules` / `target` /
`__pycache__` below a root are skipped, since they're almost never where you
want to land. A hidden directory you register *explicitly* still shows up.
Symlinked subdirectories are not followed (cycles), but an explicitly added
symlink is resolved and works as a root.

### Other commands

| Command | What it does |
| --- | --- |
| `cdm list` | The merged tree as plain text |
| `cdm list --flat` | One absolute path per line (script-friendly) |
| `cdm list --roots` | The configured roots with their depths |
| `cdm remove <dir>…` | Unregister a root |
| `cdm prune` | Drop roots whose directories no longer exist |
| `cdm stats` | Show directories ranked by how often they've been picked |
| `cdm config` | Show the `config.yaml` path and its effective values |
| `cdm edit` | Open the config in `$VISUAL` / `$EDITOR` (validated after) |
| `cdm find <query>` | Print the best fuzzy match (for scripts) |
| `cdm pick [query]` | The interactive picker, optionally pre-filtered |
| `cdm init <bash\|zsh\|fish>` | Print a shell function that cds for you |

### Keys in the picker

Type to filter. Matching is basename-first: a slashless query matches each
directory's own name, so `tarp` finds `tarpi` and nothing else — letters
scattered across ancestor segments (`…/suno-downloader/tampermonkey`) don't
count. Only when nothing matches by name does it fall back to the whole
relative path, and a query containing `/` (`projects/cdm`) always matches the
path. The selection lands on the best-scoring match, and the counter shows
direct matches rather than visible rows.

Every pick (Enter in the picker, or a successful `cdm find`) is counted in
`stats.json` (see [Config](#config)). Frequently picked directories rank
first when browsing — siblings sort by pick count, then recency — and while
searching, frequency adds a logarithmically-scaled bonus to the match score,
so your usual `alp…` directory beats an equally good textual match you've
never opened. The status line shows `used ×N` for the highlighted row.
`↑`/`↓` or `Ctrl-N`/`Ctrl-P`
move, `←`/`→` fold/unfold the tree, `PgUp`/`PgDn`/`Home`/`End` jump,
`Enter` cd's there, `Esc`/`Ctrl-C` cancels (exit code 130, nothing printed).

If there is no terminal (e.g. output is piped), bare `cdm` falls back to
listing paths one per line instead of trying to draw a UI.

## Shell integration

The picker draws its UI to stderr and prints only the chosen path to stdout,
so plain `` cd $(cdm) `` works. For cancel-safe `cd`-ing (esc shouldn't send
you home), install the function:

```sh
# bash / zsh  (~/.bashrc or ~/.zshrc)
eval "$(cdm init bash)"        # or: cdm init zsh

# fish  (~/.config/fish/config.fish)
cdm init fish | source
```

After that, bare `cdm` picks and cds; `cdm add …` etc. still call the binary.

## Config

`$XDG_CONFIG_HOME/cdm/paths.json` (default `~/.config/cdm/paths.json`):

```json
{
  "version": 1,
  "roots": [
    { "path": "/home/you/Dev", "depth": 2 },
    { "path": "/home/you/.config", "depth": 1 }
  ]
}
```

Paths are stored absolute and canonicalized. Writes are atomic (temp file +
rename). A malformed config is reported as an error and left untouched —
fix it with `cdm edit` or delete it.

Usage counts live next to it in `$XDG_CONFIG_HOME/cdm/stats.json`, written
whenever a directory is picked:

```json
{
  "version": 1,
  "counts": {
    "/home/you/Dev/projects/tarpi": { "count": 12, "last_used": 1765276800 }
  }
}
```

(`last_used` is a Unix timestamp.) A corrupt `stats.json` only loses the
ranking — `cdm` warns and starts fresh rather than failing. `cdm prune`
drops counts for directories that no longer exist; delete the file to
reset all ranking.

UI preferences live in `$XDG_CONFIG_HOME/cdm/config.yaml`. Every field is
optional; a missing file means the defaults shown here (today's behavior).
An invalid file warns and falls back to defaults instead of failing:

```yaml
expand_behavior: expand_all_the_time # or expand_once_search | expand_current_only
margin: 0                            # extra horizontal margin, in terminal cells
search_location: top                      # or bottom
```

- `expand_behavior`: `expand_all_the_time` keeps the whole tree expanded
  (manual `←`/`→` folds apply). `expand_once_search` collapses to the
  top-level roots while the search input is empty, expands when typing
  starts, and collapses again when the input is cleared.
  `expand_current_only` expands only the selected row and its ancestors;
  every other branch stays collapsed (searching still expands to matches).
- `margin`: extra cells of horizontal margin beyond the built-in 2-cell
  padding, pushing everything away from the screen edges.
- `search_location`: `top` puts the search prompt above the tree (default);
  `bottom` puts it below the tree, with a blank line between the prompt
  and the status line at the very bottom. (The old key name `search_loc`
  is still accepted as an alias.)

`cdm config` prints the file path and the values currently in effect.

## How the tree is built

Each launch re-reads the configs and walks each root to its depth, takes the
*union* of directories any root covers, and folds that set into a trie.
Because it's a union, overlap can never duplicate a node, and a deeper
explicit root extends a shallower one's subtree exactly as far as its own
depth reaches. Fresh runs pick up directories you created or deleted since
the last launch — there is no cache to go stale.

One consequence: `cdm add / -d 3` will happily walk a great many directories.
Depth is your responsibility.

## Development

```sh
cargo test            # unit tests (scan/merge/filter) + CLI end-to-end tests
cargo build --release
```
