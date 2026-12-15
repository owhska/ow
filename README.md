# ow

A [Micro GNU Emacs](https://github.com/troglobit/mg)-style editor rewritten in Rust, with **Vim modal editing**, **built-in Git** (libgit2, no `git` binary needed) and **wide syntax highlighting**.

Binary name: `ow`.

```bash
cargo build --release      # target/release/ow
ow [+LINE] [FILE...]       # ow --help, ow --list-languages

```

## Editing model

OW combines Vim's modal editing with the non-navigation commands and workflow of Emacs.

- **Vim** owns cursor navigation, motions, operators and modal editing.
- **Emacs-style commands** provide editing operations, kill ring, search, buffers, windows, files and command execution.
- **Space Leader** provides a consistent namespace for project, window, buffer and Git operations.

## AI inline completion

The existing local completion remains available. AI completion is disabled by default; run `M-x toggle-ai-completion` to enable or disable it. Once enabled and configured, OW requests an inline suggestion after a short pause while typing at the end of a file line. The full suggestion, including additional lines, appears as dim text before the following buffer content; press `M-a` to accept it. `TAB` / `S-TAB` continue to cycle local suggestions or indent / unindent when no local suggestions are available. For generated comments, documentation, and user-facing strings, AI suggestions are instructed to use Brazilian Portuguese or English (never Spanish), following nearby text when possible and otherwise preferring English.

Configure OpenAI-compatible providers in `~/.config/ow/ow.json` (or `$XDG_CONFIG_HOME/ow/ow.json`):

```json
{
  "provider": {
    "my-provider": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "Example provider",
      "options": {
        "baseURL": "https://api.example.com/v1",
        "caCert": "/absolute/path/to/custom-ca.pem"
      },
      "models": {
        "code-model": {
          "name": "Example code model"
        }
      }
    }
  }
}
```

In OW, run `M-x ai-select-provider`, `M-x ai-select-model`, then `M-x ai-set-api-key`; use `M-x toggle-ai-completion` to turn suggestions on. The API key prompt is masked; keys are stored separately per provider under `ai-keys/` with owner-only permissions on Unix. OW saves the selected provider, model, and enablement preference into `ow.json`. Requests use the provider's `/chat/completions` endpoint and include nearby code context, so the current code is sent to that provider. Requests run in the background; only one request is active at a time, and stale responses are ignored.

For compatibility, OW reads the old `ai.json` if `ow.json` does not exist; new settings are written to `ow.json`.

To add personal rules for suggestions, create a plain-text `prompt` file at `~/.config/ow/prompt` (or `$XDG_CONFIG_HOME/ow/prompt`). OW reads it for each request, so edits take effect without restarting. For example:

```text
Prefer simple solutions that match the surrounding code style.
Use existing project conventions and avoid adding unnecessary dependencies.
```

`caCert` is optional; remove it when the provider uses a publicly trusted certificate. For a private CA or a missing intermediate, set it to the path of a local PEM certificate inside that provider's `options` (a `~/...` path is also supported). OW adds that certificate to its bundled public roots and keeps TLS verification enabled. The server should still be configured with its complete certificate chain when possible.

## SQL through MCP

Add an `mcp` object alongside `provider` in `~/.config/ow/ow.json` (or `$XDG_CONFIG_HOME/ow/ow.json`). Each enabled local server needs a command array that starts an MCP server:

```json
{
  "mcp": {
    "my-database": {
      "type": "local",
      "command": [
        "npx",
        "-y",
        "@modelcontextprotocol/server-postgres",
        "postgresql://USER:PASSWORD@HOST:5432/DATABASE"
      ],
      "enabled": true
    }
  }
}
```

Run `M-x sql-command`, choose an enabled database, and type SQL in the new buffer. OW offers common SQL keywords as completion candidates and asynchronously loads table names from `information_schema.tables`; start typing a keyword or table name and use `TAB` to accept a suggestion. Run `M-x sql-refresh-schema` to reload names after schema changes. `M-RET` (Alt+Enter) executes the SQL statement under the cursor, or the selected text when a selection is active. `C-c C-r` is an alternative for terminals that don't distinguish modified Enter keys. Run `M-x sql-stop` to cancel an active query; this terminates its local MCP process, which OW will restart for the next query. The database driver may not be able to roll back work already started on the server. The result opens in a pane below as a table, with the selected database and table references inferred from the SQL at the top; table headers, borders and common value types are highlighted using the active theme, and the query buffer's current Vim mode is preserved. OW enables the Kitty keyboard protocol where supported so modified Enter keys can be distinguished. OW reuses a local MCP process for the editor session, uses its `query` tool with the SQL text, and waits up to 30 seconds for each MCP response. Table output displays at most 200 rows and 20 columns.

The connection string is stored in the config and passed to the configured process as a command-line argument. Protect the file with restrictive permissions (for example, `chmod 600 ~/.config/ow/ow.json`) and use a database account with only the permissions needed. OW sends the SQL as written; only configure MCP servers and databases you trust.

## HTTP requests

Run `M-x http-command` to open an editable request buffer. Put the method and URL on the first line, headers on following lines, then a blank line and an optional body:

```http
POST https://api.example.com/v1/items
Content-Type: application/json
Accept: application/json

{"name":"example"}
```

`M-RET` or `M-x http-send` sends the request; the status, response headers and body appear in a response pane. Run `M-x http-stop` to cancel the active request; cancellation is checked between network operations, so an operation already blocked on the network may continue until it completes or reaches its 30-second timeout. Valid JSON response bodies are pretty-printed and syntax-highlighted; other bodies are shown as received. Supported methods are `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD` and `OPTIONS`. Run `M-x http-set-token` to enter a Bearer token; OW masks it while typing, applies it as `Authorization: Bearer ...` unless the request already has an `Authorization` header, and keeps it only in memory for the current session. Enter an empty token to clear it. Redirects (including relative `Location` paths) are followed up to eight times; authentication and cookie headers are removed when the redirect changes origin. Response bodies are limited to 2 MiB.

## Emacs core

Emacs-style functionality for operations outside Vim's navigation and modal editing:

- Kill ring: `C-k`, `C-w`, `M-w`, `C-y`, `M-y`, `M-d`, `M-DEL`.
- Mark and region: `C-SPC`, `C-x C-x`, `C-x h`.
- Undo/redo: `C-/`, `C-_`, `C-x u`, `M-_`; Vim Insert sessions and multi-step conflict/block edits are grouped as one undo action.
- Incremental search: `C-s`, `C-r` (smart-case).
- Query-replace: `M-%` (`y` / `n` / `!` / `.` / `q`).
- Numeric arguments: `C-u`, `M-3`.
- Files and buffers: `C-x C-f`, `C-x C-s`, `C-x C-w`, `C-x s`, `C-x b` / `C-e`, `C-x k`, `C-x C-b`, `C-x d`.
- Quit: `C-x C-c` or `M-q` (prompts if file buffers have unsaved changes).
- `M-x` with fuzzy command completion.
- Windows: `C-x 2` split below, `C-x 3` split right, `C-x 1` delete other windows, `C-x 0` close current window, `C-x o` switch window.
- Auto-indent, `M-;` comment toggle, `TAB` / `S-TAB` indent/unindent. In Insert mode, code completion suggests identifiers from the current file, open buffers and project source files; `TAB` / `S-TAB` previews suggestions, `RET` inserts a newline, and `ESC` closes suggestions while keeping the preview.
- Tab-vs-space detection, CRLF preservation, bracketed paste, OSC 52 clipboard, auto-revert of unmodified buffers.

`C-h b` lists the available key bindings.


### Additional Vim commands

- `f{char}`, `F{char}`, `t{char}`, `T{char}` find/till a character on the current line; `;` and `,` repeat in the same or reverse direction.
- `m{a-z}` sets a local mark; `'{a-z}` jumps to its line and `` `{a-z} `` jumps to its exact position.
- `%` jumps between matching `()`, `[]`, and `{}` delimiters.
- `C-v` enters Visual Block mode; rectangular selections can be yanked, deleted or changed.
- `SPC r f` opens recent files; `SPC r s` opens persistent search history; `SPC b m` bookmarks the current file, `SPC b b` opens bookmarks, and `SPC b d` removes the current file from bookmarks. Harpoon-style quick files are separate: `SPC a` adds the current file, `SPC A` opens the list (`d` deletes the selected item), and `SPC 1`–`SPC 4` jump to the first four quick files.
- `M-x` prioritizes persistent command history before the full command list.
- `C-n` in Normal mode selects all whole-word occurrences under point and enters multi-cursor Insert mode; typed characters are inserted at each occurrence.
- A lightweight session file restores open file paths and cursor positions when OW starts without file arguments.
- `.` repeats the last Insert-mode change, including `o` / `O` line creation.
- `ip` / `ap` select inner / around paragraphs; nested delimiter text objects can span lines.
- `]c` / `[c` navigate merge-conflict start markers; `SPC g C` / `SPC g T` keep ours / theirs for the conflict at point.
- `SPC g m` opens a three-pane merge resolver with ours and incoming changes above an editable result; `1` / `2` copy a side into the result, `RET` applies it, and `q` cancels.
- Registers `+` and `*` integrate with the system clipboard; delete registers `1`–`9` are rotated in memory.
- `n` / `N` repeat the last search forward / backward; `*` / `#` search the word under the cursor.
- `R` enters overwrite mode; `ESC` returns to Normal mode.
- `"{register}` selects a named register for the next operator or paste. Registers are held in memory for the current editor session.

### Language Server Protocol

- `M-x lsp` starts or stops the server for the current file. `M-x lsp-servers` lists supported servers and installs/updates them; `M-x lsp-diagnostics` opens the workspace diagnostics.
- `gd` requests the LSP definition when a server is active, otherwise it retains OW's current-file heuristic. `K` opens hover documentation and `gK` opens signature help.
- `SPC v d` displays diagnostics for the current line in a floating window.
- The initial catalog includes rust-analyzer, gopls, Pyright, vtsls, TypeScript Language Server, Bash Language Server and YAML Language Server. vtsls is the default for TypeScript/JavaScript files; the TypeScript Language Server remains available in the manager as an alternative. npm is required for the Node-based servers; Go and rustup are required for their respective servers.
- npm and Go server files are stored under `$XDG_DATA_HOME/ow/lsp` (or `~/.local/share/ow/lsp`); rust-analyzer is installed through rustup. OW communicates with each server over the standard LSP stdio protocol.

## Vim modal editing

### Modes

- `NORMAL`
- `INSERT`
- `VISUAL`
- `VISUAL LINE`
- `VISUAL BLOCK`

The current mode is displayed in the status line. Vim motions and operators are handled by the modal layer; existing Emacs `C-x` command sequences are preserved. `C-e` opens the buffer switcher, like `C-x b`.

### Normal mode

| Keys | Action |
|---|---|
| `h` / `j` / `k` / `l` | Left / down / up / right |
| `w` / `b` / `e` | Next word / previous word / word end |
| `W` / `E` / `B` / `ge` / `gE` | Big-word and backward word-end motions |
| `gj` / `gk` | Move by a wrapped screen line |
| `gd` / `gD` | LSP definition; current-file text heuristic when LSP is off |
| `g_` / `{` / `}` | Last nonblank character / previous or next paragraph |
| `0` / `^` / `$` | Line start / first nonblank / line end |
| `gg` / `G` | Buffer start / buffer end |
| `M` / `zz` / `zt` / `zb` | Middle of screen / center, top, or bottom cursor position |
| `C-f` / `C-b` | Scroll forward / backward by half a page |
| `C-u` / `C-d` | Scroll up / down |
| `i` / `I` | Insert at cursor / first nonblank |
| `a` / `A` | Append after cursor / end of line |
| `o` / `O` | Open line below / above |
| `v` / `V` / `C-v` | Visual / Visual Line / Visual Block mode |
| `{count}{motion}` | Repeat a motion (`3j`, `2w`, `5G`) |
| `d/c/y{motion}` | Delete / change / yank (`dd`, `3dw`, `d$`, `dgg`) |
| `d/c/y i{object}` | Inner text object (`ciw`, `diw`, `yi"`) |
| `d/c/y a{object}` | Around text object (`daw`, `da"`, `ca(`) |
| Text objects | `w`, `p`, quotes, `()`, `[]`, `{}`, `<>`; nested delimiters may span lines |
| `x` / `D` / `Y` | Delete character / to line end / yank line |
| `p` / `P` | Paste after / before cursor |
| `r{char}` / `~` | Replace character / toggle case |
| `gJ` / `gwip` | Join lines without a space / reflow paragraph |
| `g~{motion}` / `gu{motion}` / `gU{motion}` | Toggle / lowercase / uppercase text |
| `U` | Restore the current line to its previous changed state |
| `.` | Repeat the last Insert-mode change (`i/a/o/O/R` and typed edits) |
| `C-n` | Multi-cursor edit all occurrences of the word under point |
| `u` / `C-r` | Undo / redo |

### Insert mode

`i`, `I`, `a`, `A`, `o` and `O` enter Insert mode.

- `ESC` / `C-[` returns to Normal mode.
- `RET` inserts a newline with auto-indent.
- Contextual identifier suggestions use the current file, open buffers, project source files and built-in language words (including Python, Rust, JavaScript/TypeScript, C/C++ and Go), with a generic programming vocabulary for other languages. `TAB` / `S-TAB` previews the next / previous suggestion directly in the text; `RET` always inserts a newline. `ESC` closes suggestions while keeping the preview, then returns to Normal mode.
- Without suggestions, `TAB` / `S-TAB` indents / unindents.
- Automatic pairing for `()`, `{}`, `[]`, `""`, `''` and `<>`.

### Visual mode

- `v`: character-wise selection.
- `V`: line-wise selection.
- `C-a`: select the entire buffer.
- `J` / `K`: move selected lines down / up.
- `d`: delete selection.
- `y`: yank selection.
- `c`: change selection.
- `o` / `O`: move the active end of the selection.
- `u` / `U` / `~`: lowercase / uppercase / toggle case.
- `C-v`: rectangular block selection; `d` deletes, `y` yanks, `c` changes the block.
- `ESC`: return to Normal mode.

Normal-mode macro recording (`q{register}` / `@{register}`) is intentionally not implemented; `q` is not assigned to macros.

## Space Leader

`SPC` is the Leader key.

| Key | Action |
|---|---|
| `SPC f` | Find file in project |
| `SPC r f` | Recent files |
| `SPC r s` | Search history |
| `SPC a` | Add current file to quick files |
| `SPC A` | Open quick-file list; `d` deletes the selected item |
| `SPC 1`–`SPC 4` | Jump to quick file 1–4 |
| `SPC b m` | Bookmark current file |
| `SPC b b` | Open file bookmarks |
| `SPC b d` | Remove current file from bookmarks |
| `SPC p g` | Search text in project |
| `SPC e` | Open directory explorer |
| `SPC z` | Toggle the left project-tree sidebar; expand directories and open files in new windows on the right |
| `SPC TAB` | Next buffer |
| `SPC S-TAB` | Previous buffer |
| `SPC t` | Open an interactive terminal in a pane below |
| `SPC w w` | Save buffer |
| `SPC w q` | Close focused window; quit if it is the last window |
| `SPC q` | Close buffer |
| `SPC s` | Search current buffer |
| `SPC w v` | Vertical split |
| `SPC w s` | Horizontal split |
| `SPC w h/j/k/l` | Switch window focus |
| `SPC r r` | Query-replace word under cursor |
| `SPC ←/→/↑/↓` | Resize window split |
| `C-x o` | Switch focus between the terminal and editor panes when a terminal is open |
| `SPC x` | Select directory |
| `SPC X` | Select directory from home and set it as workspace root |

Additional existing shortcuts:

| Key | Action |
|---|---|
| `C-p` | Find file in project |
| `C-e` | Switch to buffer (same as `C-x b`) |
| `S-Right` / `S-Left` | Next / previous buffer |

## Git

All Git operations use **libgit2**, without requiring the `git` executable.

### Space Leader Git (`SPC g`)

| Key | Action |
|---|---|
| `SPC g s` | Git status |
| `SPC g d` | Diff current file |
| `SPC g D` | Diff entire repository |
| `SPC g l` | Repository log |
| `SPC g L` | Current file log |
| `SPC g b` | File blame |
| `SPC g B` | Blame current line |
| `SPC g a` | Stage current file |
| `SPC g u` | Unstage current file |
| `SPC g c` | Commit |
| `SPC g A` | Amend commit |
| `SPC g o` | Checkout branch (`-b name` creates a branch) |
| `SPC g r` | Restore file from HEAD (confirmation required) |
| `SPC g n` | Next changed hunk |
| `SPC g p` | Previous changed hunk |
| `SPC g F` | Pull (fast-forward only) |
| `SPC g P` | Push |
| `SPC g z` | Save stash (including untracked files) |
| `SPC g S` | List stashes |
| `SPC g Z` | Apply latest stash |
| `SPC g X` | Drop latest stash |
| `SPC g C` / `SPC g T` | Resolve current conflict: keep ours / theirs |
| `]c` / `[c` | Next / previous merge-conflict start marker |

## Dired — Explorador de arquivos

Abra o Dired com `SPC e` ou `Ctrl-x d`.

### Navegação

| Tecla | Ação |
|---|---|
| `j` / `k` | próxima / entrada anterior |
| `h` | subir para o diretório pai |
| `l` / `Enter` | abrir arquivo ou entrar no diretório |
| `gg` / `G` | topo / fim da listagem |
| `Ctrl-f` / `Ctrl-d` | rolar para baixo |
| `Ctrl-b` / `Ctrl-u` | rolar para cima |
| `q` | fechar Dired |

### Operações

| Tecla | Ação |
|---|---|
| `c` | copiar entrada selecionada |
| `x` | recortar entrada selecionada |
| `p` | colar no diretório atual |
| `r` | renomear entrada selecionada |
| `d` | excluir entrada selecionada |
| `%` | criar arquivo ou diretório |
| `R` | atualizar a listagem |

A cópia pode ser colada repetidamente. O recorte move a entrada quando colada. Para criar um diretório, informe um nome terminado em `/`.

### Original Emacs-style Git shortcuts

The existing `C-x` bindings remain available.

| Key | Action |
|---|---|
| `C-x g` / `C-x v d` | Open Git status |
| `C-x v =` / `C-x v D` | Diff current file / entire repository |
| `C-x v l` / `C-x v L` | Repository log / current file log |
| `C-x v g` / `C-x v b` | File blame / current-line blame |
| `C-x v a` / `C-x v u` | Stage / unstage current file |
| `C-x v c` / `C-x v A` | Commit / amend |
| `C-x v o` | Checkout branch |
| `C-x v r` | Restore file from HEAD |
| `C-x v n` / `C-x v p` | Next / previous changed hunk |
| `C-x v F` / `C-x v P` | Pull / push |

### Git status buffer

The status buffer provides interactive operations:

| Key | Action |
|---|---|
| `s` | Stage |
| `u` | Unstage |
| `RET` | Visit file |
| `d` | Diff |
| `D` | Full repository diff |
| `c` | Commit |
| `C` | Amend |
| `l` | Log |
| `b` | Checkout |
| `x` | Discard changes |
| `P` | Push |
| `F` | Pull |
| `g` | Refresh |

### Live Git integration

The mode line displays branch, ahead/behind status and staged/modified/untracked counts.

A Git gutter compares the buffer with HEAD:

- `▎` added or modified lines.
- `▁` deleted lines.

The gutter updates live while editing.

## Project commands

| Key | Action |
|---|---|
| `C-x p f` | Fuzzy find-file over tracked and untracked files |
| `C-x p g` | Regex grep over the project |
| `SPC f` | Project file finder |
| `SPC p g` | Project grep |

Project file search falls back to a directory walk outside Git repositories.

Project find-file shows a centered Telescope-style popup with its input at the top; type to fuzzy-filter and use arrow keys / `RET` to open a file. Project grep keeps its first query prompt at the bottom, then opens a popup with matching file and line entries on the left and a preview pane on the right, showing up to twelve lines before and after the selected match. Type to narrow results, use arrows and `RET` to visit a match, or `ESC` to return to the current buffer. Grep scans files in parallel (up to 8 workers) and stops once it has enough matches; results remain available to `M-g n` / `M-g p`.

Other choice-based prompts, including buffer switching, recent files and themes, use the same centered popup. The `:` and `M-x` command inputs remain at the bottom.

## Syntax highlighting

Approximately 70 languages are supported through syntect's bundled syntax definitions and additional built-in tokenizers.

Syntect support includes Rust, C/C++, Go, Python, JavaScript, Java, C#, PHP, Ruby, Lua, Haskell, SQL, Shell, Markdown, YAML, JSON, HTML, CSS, LaTeX, Diff and more.

Additional built-in tokenizers cover TypeScript, TSX, Kotlin, Swift, Zig, Dart, Elixir, Julia, TOML, INI, `.conf`, `.env`, Dockerfile, CMake, HCL/Terraform, Nix, Protobuf, GraphQL, PowerShell and Vim script.

Highlighting is incremental and restarts near the viewport in huge files.

- `M-x set-language` overrides language detection.
- Default colors come from the custom palette in `syntax::palette`.
- The `reverse` theme uses the standard `ow` editor background while retaining its own UI colors, with cyan keywords, light-blue functions, tomato strings, pale-green types, and golden variables. Choose it with `M-x set-theme` and select `reverse`, or set `OW_THEME=reverse`.
- The `vim-vim` theme uses the standard `ow` editor background while retaining its own UI colors and supplied dark Vim syntax palette. Choose it with `M-x set-theme` and select `vim-vim`, or set `OW_THEME=vim-vim`.
- `M-x set-theme` selects a theme and saves it in `~/.config/ow/theme`. The `vim-default-light` theme uses the Vim default light palette on a black background, comments in `#875fff`, and a LightYellow search background.
- The `solar` theme uses a pale yellow background, black text, reddish-orange strings, blue bold functions, and a light-green cursor/status bar. Select it with `M-x set-theme`, and the choice is saved.
- The `ska` theme uses the same palette as `solar`, with a `#F2DF85` background. Select it with `M-x set-theme`, or set `OW_THEME=ska`.
- The `github-dark` theme uses GitHub's dark palette. Choose it with `M-x set-theme` and select `github-dark`, or set `OW_THEME=github-dark` (also accepted: `dark` and the legacy `InspiredGitHub` alias).
- The `basic` theme uses a `#BFB7B1` background and restrained red-and-charcoal syntax highlighting: keywords, booleans, and string escapes are red; functions, types, and strings use bold charcoal; variables remain charcoal; comments stay purple. Git status marks staged files green and unstaged/untracked files red; diffs use green for additions and red for removals; logs highlight commit IDs in red and subjects in bold charcoal. Select it with `M-x set-theme` and choose `basic`, or set `OW_THEME=basic`.
- `OW_THEME=<theme name>` overrides the saved theme. Solarized and Base16 themes are not listed.
- Add language support through `src/langs.rs`.

Run `M-x toggle-line-numbers` to show or hide line numbers. The choice is saved in `~/.config/ow/line-numbers` (or `$XDG_CONFIG_HOME/ow/line-numbers`).

## Automatic formatting

Automatic formatting is disabled by default. Run `M-x toggle-format-on-save` to enable or disable it; the choice is saved in `~/.config/ow/format-on-save` (or `$XDG_CONFIG_HOME/ow/format-on-save`). When enabled, OW reads `~/.config/ow/formater` (or `$XDG_CONFIG_HOME/ow/formater`). Add one filetype and formatter list per line:

```text
python = ruff_format
javascript = prettierd, prettier
typescript = prettierd, prettier
javascriptreact = prettierd, prettier
typescriptreact = prettierd, prettier
json = prettierd, prettier
css = prettierd, prettier
```

List fallback formatters separated by commas; OW uses the first installed one. The older Lua-style entries with braces and quotes are still accepted. OW adapts `ruff_format`, `prettierd`, `prettier`, and `stylua` to their stdin interfaces; other names are run as executables that read stdin. It searches ancestor project directories for `node_modules/.bin`, `.venv/bin`, `venv/bin`, and `env/bin` before falling back to `PATH`, so project-local tools work without changing the launch environment. If no configured formatter is installed, formatting is skipped silently. For Python, if Ruff reports an inconsistent unindent, OW will correct a single one-space indentation outlier between adjacent assignments when the intended indentation is unambiguous, then retry formatting. Other syntax errors are reported without changing the buffer. Formatting has a 1500 ms timeout; if an installed formatter fails or times out, OW reports the issue and saves the unformatted buffer.

## Known limitations

- Vim macro recording/playback (`q{register}` / `@{register}`) is intentionally not implemented; `q` is not bound to macros.
- `.` currently repeats Insert-mode changes (`i`, `a`, `o`, `O`, `R`) and typed edits; it does not yet replay every delete/change operator sequence.
- Multi-cursor editing currently selects whole-word occurrences with `C-n` and synchronizes typed characters; it is not a full arbitrary-cursor engine.
- Per-hunk Git stage/reset, a full undo tree, crash-recovery snapshots, and advanced Dired operations are not implemented.
- `.mg` startup files/extensions and tags/cscope are not implemented.

Push/pull use ssh-agent or the Git credential helper. These operations have not been tested against a real remote.

## Layout

| File | Responsibility |
|---|---|
| `buffer.rs` | Text, undo and search |
| `editor.rs` | Modes, prompts and dispatch |
| `commands.rs` | Emacs commands and keymap |
| `vim.rs` | Vim modal editing and Leader bindings |
| `gitcmds.rs` | Git and project commands |
| `git.rs` | libgit2 wrapper |
| `syntax.rs` / `langs.rs` | Syntax highlighting |
| `ai.rs` | OpenAI-compatible inline completion |
| `ui.rs` | ratatui rendering |

## Tests

```bash
cargo test
```

Includes unit tests and end-to-end tests through simulated key events, including a complete Git workflow.

