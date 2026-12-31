<p align="center"><img src="assets/icons/null-term.svg" width="160" alt="null-term icon"></p>

# null-term

A GPU-native, AI-ready terminal built with [GPUI](https://www.gpui.rs) in Rust.

- **Fast and light**: renders straight to the GPU, no WebView or Electron.
- **Agent workspace**: runs CLI agents (Claude Code, Codex, Gemini, …) in panes, tracks their state, and notifies you when they need you.
- **Built-in MCP server**: lets agents read panes and run commands under your permission policy.
- **Remote and files**: SSH and Teleport hosts, SFTP and FTP/FTPS file panel in one app, with your own files next to it if you like, with `scp` for single files on hosts without SFTP. From the next start, the SSH and FTP hosts used last come first in the sidebar; in the command palette they do at once. The search above them finds hosts by name and tag, and Teleport nodes by name and label.
- **Customizable**: themes, fonts, cursor, backgrounds, and per-host appearance rules.

> Status: early development.

## Install

Packages are on the [releases page](https://github.com/null-variable/null-term/releases). They are not signed with an Apple or Microsoft certificate yet, so the first start needs one more step:

- **macOS**: open null-term once and dismiss the warning, then choose **Open Anyway** in System Settings → Privacy & Security.
- **Windows**: if SmartScreen appears, choose **More info** → **Run anyway**.

With Homebrew on macOS:

```sh
brew tap null-variable/tap
brew trust --cask null-variable/tap/null-term
brew install --cask null-variable/tap/null-term
```

## Pictures

Programs can show pictures in a pane with the [kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) or sixel, also over SSH. With the former, they have to send the data itself, as PNG, RGB or RGBA: null-term does not open files that a program names. Animations, cut-outs and layers work as well. Unicode placeholders and places relative to another picture are not supported.

## Sidebar

`Cmd+B` (`Ctrl+Shift+B` on Linux and Windows), `Sidebar: Toggle` in the command palette, or `◧` in the title bar hides the sidebar and shows it again. A click on the title of a part, such as Hosts, folds only that part. New windows and the next start keep your last choice.

A right click on a session renames or closes it. `Tab: Rename` in the command palette renames the one in front. Without a name, a session shows the title of its program.

## Files

A click on a file of this computer in the file panel opens it in a tab above the terminals; `Terminal` there, or a click on a session, brings the terminals back. Text can be edited, and `Cmd+S` (`Ctrl+S` on Linux and Windows) saves it. If another program changed the file in the meantime, null-term asks before it overwrites it. Closing the tab, the window or the app asks about files that are not saved. Pictures and PDF files are shown as such, and so are videos, as far as the player of the system knows them. On Linux that is GStreamer with its plugins, such as `gstreamer1.0-plugins-good` and `gstreamer1.0-libav` on Debian and Ubuntu. For other files, and text over 5 MB, there is a button that opens them in another app.

`Preview` shows a Markdown file as it is meant to look, with what you typed so far. A click on a link there opens the web page or the file.

A double click on a file in the file panel of a host, or `Open` there, opens it in a tab as well, over SFTP and FTP and on Teleport nodes. Every save goes back to the host. If the file there has changed in the meantime, the tab asks before it overwrites it, and it tells when the host could not be reached. Closing the tab then asks first, as what you saved would be lost. Pictures, PDF files and videos of hosts can have up to 64 MB.

Files opened from Changes and Commits show only the parts that changed and cannot be edited. `Side by Side` puts the old lines next to the new ones, and `Open File` opens the file itself.

## Changes, commits and agent usage

The sidebar on the right has tabs about the folder of the focused session, if it is on this computer:

- **Changes** lists the files that differ from the last commit, new ones included. A click on a file opens what changed in it, and the arrow next to it shows the lines in the list. The list follows along while an agent works.
- **Commits** lists the newest commits of the branch. A click on one shows what it changed.
- **Usage** lists the last sessions of Claude Code, Codex and Gajae Code in the folder, with the model and tokens, from the files that these agents keep on your computer. `Resume` goes on with one in a new tab.

null-term only shows these, and does not stage or commit. The command palette has them as `Changes Panel: Toggle`, `Commits Panel: Toggle` and `Agent Usage Panel: Toggle`.

## Broadcast input

`Pane: Toggle Broadcast Input in Tab` in the command palette sends what you type and paste to every pane of the tab. `Pane: Add to or Remove from Broadcast` chooses single panes instead, and `Pane: Broadcast to Hosts by Tag` those in the tab whose host has a tag that you choose. The panes that take part get a yellow border, and the status bar shows how many there are. Panes on hosts marked `danger = true` stay out, also when you broadcast by tag. Adding one as a single pane asks each time, and it then gets what you type but no pastes.

## Teleport

With `tsh` installed, the sidebar lists the nodes of your Teleport cluster and the status bar shows when the login ends. A click on a node, or `tsh:` in the command palette, opens it in a new tab. The file panel shows the files of the node, over SFTP with the SSH settings that `tsh config` prints. If the login leads to several clusters, `Cluster` above the nodes switches between them. `Request access…` lists the nodes that you may ask for: `tsh ssh` then asks for the reason in the new tab, waits for the approval and connects. `Databases and Kubernetes…` lists those of the cluster. For a database, it types `tsh db connect`, or `tsh proxy db` for a port on your computer, into a new shell, and you add the database user and press Enter. A Kubernetes cluster opens a shell in which `kubectl` reaches it, and your own `kubectl` settings stay as they are. `Log in` asks for the address of the cluster and for your Teleport user, whose name may differ from the one on this computer. `Open Browser` opens the website of the single sign-on, and `Use Terminal` asks for the password in a new tab. If the cluster has no single sign-on, `tsh` cannot log in with the browser, and null-term tells you so before it opens a tab. Panes on nodes join broadcast input only after you agree, and agents always have to ask before they type there. If `tsh` is not found, set `tsh_path` under `[teleport]` in `config.toml`.

## Files that are already there

A file with the same name stays until you choose `Overwrite`, `Keep both` or `Skip` in the file panel. `Keep both` copies to a free name like `a (2).txt`. If several files wait for an answer, `Overwrite all` and `Skip all` answer for all of them.

## Pasting files

Copy files in the file manager and choose `Paste` in the file panel to upload them to the folder it shows.

## Pausing transfers

`Pause` next to a transfer in the file panel keeps what is already copied, and `Resume` goes on from there. If the file has changed in the meantime, or an FTP server does not tell its time and size, the copy starts over. A failed transfer has `Retry`, which also starts over. An update that keeps your sessions has to wait until no transfer is running or paused.

Up to three files are copied at the same time over one connection, and the others wait. `parallel_transfers` under `[files]` in `config.toml` changes that, from 1 to 10. It also counts for open connections.

## Editing files on a host

`Edit in Another App` in the file panel opens the selected file in the text editor of your computer, and every save goes back to the host while the panel is connected. If the file on the host has changed in the meantime, the panel asks before it overwrites it. The copy stays in the temporary directory of the system, where only you can read it.

## FTP

`+` next to the hosts in the sidebar also saves FTP servers. A click on one, or `ftp:` in the command palette, shows its files in the file panel. The connection is encrypted with explicit TLS. For a server without it, choose `Connect without encryption`, or set `allow_plain_ftp = true` for the host in `config.toml`: everybody on the way can then read the password and the files, and the panel says so. The panel asks for the password unless it is saved in the keychain of the system. Without a user, like `ftp.example.com`, it logs in as `anonymous`.

`Browse…` next to `Private key` picks the key of an SSH host from your files. null-term can keep the password of an SSH host in the keychain of the system. For a host with a private key it keeps the passphrase of that key instead, and only `ssh` gets it, never the server.

If the file panel meets an SSH host whose key is not known yet, it shows the fingerprint and connects only after you trust it. `ssh` keeps the key in its `known_hosts` as usual. If the key of a known host has changed, the panel shows a warning with the new fingerprint and does not connect.

## Port forwarding

Set `forwards` for an SSH host in `config.toml`, written like the options of `ssh`:

```toml
[[hosts]]
name = "web"
forwards = ["L 8080:localhost:80", "R 9000:localhost:3000", "D 1080"]
```

`L` opens a port here that leads to the host, `R` one there that leads here, and `D` a SOCKS proxy. A click in the sidebar, or `forward:` in the command palette, turns one on in a tab of its own, where `ssh` can ask for a password. Another click closes the tab. If the connection ends with an error, the dot in the sidebar turns yellow and the tab tells why.

## Snippets

Save commands that you use often in `config.toml`:

```toml
[[snippets]]
name = "ping"
command = "ping -c 3 {{host}}"
```

The Agent Panel talks with coding agents that speak the [Agent Client Protocol](https://agentclientprotocol.com). Add them to `config.toml`:

```toml
[[acp_agents]]
name = "Gemini"
command = ["gemini", "--acp"]
```

A new conversation works in the repository or directory of the focused pane. It goes on while the GUI restarts.

`Earlier…` lists the conversations that the agent had in that directory, if it can go on with them. End the agent in its terminal before you go on with its conversation in the panel. For the way back, add the shell command that resumes a conversation to the agent, such as `resume = "claude --resume {{session}}"`. `Terminal` then ends the conversation in the panel and runs that command in a new tab.

On macOS and Linux, commands of the agent run in new tabs, where you can watch and type. null-term asks before each one, unless you allow them for the session. Commands such as `rm -rf` are asked about every time. The tab of a finished command stays until the agent runs the next one.

`Review` shows what changed in the repository since the last commit. Click a line to comment on it, and send all comments to the agent at once. This needs `git`.

The first of these agents also suggests shell commands. Type `#` and what you want to do in the command palette, such as `# delete logs older than 3 days`, and press Enter. `#` at an empty prompt opens the palette for that, if the shell integration is on; `suggest_on_hash = false` under `[keys]` turns this off. The agent hears your request, the system, the shell, the directory and the last 5 commands, with secrets of known kinds masked. Choosing a suggestion types it at the prompt, and you press Enter to run it. Commands that delete data, change permissions or use the network are marked, as far as the agent and null-term can tell.

`snippet:` in the command palette types one at the prompt, and you press Enter to run it. `{{host}}` becomes the host of the pane, or `localhost`. With broadcast input on, each of its panes gets the command for its own host.

## Settings

`⚙` in the title bar, `Cmd+,` (`Ctrl+,` on Linux and Windows) or `Settings: Open` in the command palette opens the settings. On macOS, they are also in the `null-term` menu, with the version and `Check for Updates…`; the command palette has these as `App: About null-term` and `App: Check for Updates` on every system. They change `config.toml` and leave its comments and order as they are, so you can also edit that file yourself. A switch or a choice applies at once, and text with Enter or when you leave the field. `Reset` takes a setting out of the file, and a value that is not allowed is not saved. Values of a list are separated by commas; put one that has a comma itself in double quotes. The pages about looks change the profile in use, and `Appearance` adds a new one that starts the same, and renames or deletes the one in use. One that another profile or a rule uses cannot be deleted, and `default` always stays. `Choose…` next to a font lists the installed fonts. `Keymap` lists every action: click `Change` and press the new key, which then replaces the old ones. Keys pressed within a second of each other become one shortcut, such as `Ctrl+A C`. `Text Shortcuts` above the list has keys that type text in the terminal.

## Theme editor

`Theme Editor` in the settings changes the colors. Every pane shows a changed color at once, and `Save` keeps it. Saving a built-in theme makes a copy in the `themes` directory next to `config.toml`. `Generate from base` makes the 16 colors from the selected one, and colors that are hard to read on the background can be fixed with a click. `Eyedropper` takes a color from anywhere on the screen; on Windows, drag from `Drag to pick` to the color. `Compare Themes` shows sample output in another theme next to the one in use.

## Recordings

The quick terminal is a window at an edge of the screen that Option+Space (Alt+Space on Linux, Ctrl+` on Windows) shows and hides from anywhere; `[quick_terminal]` in `config.toml` changes the key and the place. Wayland gives apps no such key, so set one in your desktop that runs `null-term quick toggle`. There the desktop chooses the monitor, and one without `wlr-layer-shell`, like GNOME, shows a normal window.

`Pane: Start or Stop Recording` in the command palette keeps what the focused pane shows in an asciicast v2 file. `Recording: Play` lists the recordings and plays one in a new tab; `null-term play <file>` does so in any terminal. With `agents = true` under `[recording]` in `config.toml`, a recording starts by itself once a coding agent runs in a pane, and `record = true` for a host does so for every pane that is opened on it. `workspaces = ["~/work/*"]` under `[recording]` does so once a pane enters one of those folders. Recordings are removed after 30 days, or when all of them need more than 1 GB; `keep_days` and `max_megabytes` change that. `Recording: Export without Secrets` saves a copy in which keys, tokens and passwords of known kinds are replaced by `*`. It cannot know every secret, so watch the copy before you share it. Pauses are cut to 2 seconds during playback. A recording of a larger pane wraps differently when it plays in a smaller one.

| Key | Action |
|---|---|
| Space | Pause or go on |
| ← / → | 5 seconds back or forward |
| Home / End | Start or end |
| `+` / `-` | Faster or slower |
| `[` / `]` | Previous or next end of a command |
| `/`, then `n` | Find, find next |
| `q` | Quit |

null-term asks before you close a tab or window, or quit, if that would end a running program. With `keep_alive = true` under `[mux]` in `config.toml`, sessions go on after you quit or close the last window, and are there again at the next start. Until then, an icon in the menu bar or tray opens null-term again or ends the sessions. `App: Quit and End All Sessions` in the command palette ends them too. After a restart of the computer, the same tabs and splits open with new shells in the same directories, below the output from before. Programs and remote sessions are not started again. The output is saved to disk for this, readable only by you; `restore_scrollback = false` leaves it out.

`Tab: New with Another Shell` in the command palette lists the shells of the computer. On Windows, these include the Linux distributions of WSL. New tabs there run PowerShell 7 if it is installed, or else Windows PowerShell, unless `shell` under `[terminal]` in `config.toml` names another program.

`remote: <host>` in the command palette, or `null-term remote <host>`, shows sessions that run on an SSH host and go on there when the connection ends. The host needs the same version of null-term. If a Linux host does not have it, the command palette offers to copy a program without windows to `~/.local/share/null-term` there; on others, install it so that `ssh <host> null-term` finds it. Logging in needs a key or a saved password. The nodes of Teleport have such an entry too; `tsh ssh` connects to them then. The file panel shows the files of the host there and follows the directory of the pane; it copies them from and to your computer over a connection of its own, and copies that are not done when you quit the window stop. The list of repositories stays empty in these windows.

## Notifications

While another app is in front, the system notifies you about agents that need you, commands that took long, copied files, SSH connections that fail and Teleport logins that end soon. The icon in the Dock or taskbar shows how many agents wait for you; on Linux this needs a dock that supports it, like those of Ubuntu and KDE. `agents`, `long_commands`, `transfers` and `connections` under `[notifications]` in `config.toml` turn these off; `programs` and `bell` turn on those of programs. With `quiet_hours = "22:00-08:00"` there are none at that time, also not about agents that ask for permission. A `[[notifications.workspaces]]` with a `path` such as `"~/work/*"` changes `agents`, `long_commands`, `connections`, `programs` or `bell` for the panes in those folders.

## Agents

`Agent: New` in the command palette, or the + next to Agents in the sidebar, runs an agent in a new tab. `Agent: Send Selection or Last Command` types the selected text, or else the last command with its output, directory and Git branch, into an agent in the same window that you choose, with the last one first, or into a new one that it starts in a new tab. `Ask Agent` next to a command that failed does the same with that command, if the line has room for the button. The directory and branch are left out for commands before the last one. For a conversation in the Agent Panel, the text is shown above the message field, where you can change it, and goes along with your next message unless you remove it. Known kinds of secrets are masked, and nothing is submitted until you press Enter there.

When an agent asks for permission while another app is in front, the system notification has buttons to allow it once or deny it. Requests that are too long to show in full, or that need a decision every time, can only be allowed in the app. On macOS and Windows, you can also reply to an agent that is done or needs input from its notification, which sends your message to the agent.

`null-term mcp install claude` or `null-term mcp install codex` adds the MCP server to the settings of that agent. It works for agents that run in a pane of null-term. `null-term mcp install cursor` does the same for Cursor, which runs outside of it, once you allow that in the app; `null-term mcp clients` lists such agents and `null-term mcp unpair cursor` ends it, as does Settings > MCP Permissions. That page also sets what agents may do. Reading screens, reading commands and their output, typing, running commands in new tabs, running them in open panes, opening panes, closing panes, creating git worktrees and using panes on other computers can each ask you first, be allowed or be denied. All of them ask at first. Commands that can do harm, such as `rm -rf`, or that copy files to or from other computers, such as `scp`, ask every time or can be denied altogether. Typing and running commands on other computers also asks every time, unless you deny it. An agent can split up its work: `create_worktree` starts another agent on a branch of its own, `wait_for` with `panes` returns once the first of several is done, and `read_pane` collects the result. `mux.audit.log` in `~/.local/state/null-term` (`%LOCALAPPDATA%\null-term` on Windows) lists what agents did in the last 30 days.

### In scripts

`null-term cli` lists the tools that agents have, with their arguments. In a pane, `null-term cli <tool> '<arguments as JSON>'` calls one and prints the answer as JSON, such as `null-term cli list_panes` or `null-term cli set_status '{"state":"waiting_input"}'`. The same rules apply as for agents, so a call may wait for you to allow it.

On a Linux or macOS host with null-term installed, `null-term cli get <file>` in an SSH pane or a `remote:` window sends you a file, and `null-term cli put [<folder>]` asks for files of yours. null-term on your computer asks you first, then copies through the connection of the file panel. This does not work inside `tmux`, which keeps the request to itself.

## Accessibility

null-term gives screen readers, such as VoiceOver, the text on the screen of each pane, and the names of buttons, sidebar rows and command palette entries. New output in the focused pane is announced by itself, except in programs that use the whole screen, such as `vim`.

## Build

`cargo run --release -p null-term` starts null-term. On macOS, `packaging/macos/bundle.sh` builds `null-term.app` and a `.dmg` in `target/macos`; system notifications work only from the app. On Linux, `packaging/linux/package.sh` builds a `.deb`, an `.rpm` and an AppImage in `target/linux`. On Windows, `packaging/windows/package.ps1` builds an `.msi`, and the `.exe` that updates download, in `target/windows`.

## Release

Pushing an annotated tag `v<version>` that matches the version in `Cargo.toml` builds the packages into a draft release. Its message becomes the release notes. Publishing the draft offers the update to users and updates the Homebrew cask. `release.yml` and `homebrew.yml` in `.github/workflows` list the keys they need.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
