# Flarecord

Flarecord is an independently developed client mod for Discord Phoenix on Linux x86-64. Its native Settings and plugin profiles cover Phoenix `2.0.101321` and `2.0.101652`. It includes themes, JavaScript action plugins, and built-in plugins for hiding message composer buttons, blocking telemetry, limiting repeat DM sounds, adjusting notification volume, extending voice and screenshare volume sliders, adding message shortcuts, displaying call duration, disabling call idle timeouts, and replacing X links.

## Quick install

Run:

```sh
curl -fsSL https://raw.githubusercontent.com/jade-gay/flarecord/main/install.sh | bash
```

Choose **Install or update** or **Uninstall**. The installer finds Phoenix in your Discord configuration directory and asks which copy to use if it finds more than one. Run it as your normal user. If the selected `discord-phoenix` copy is running, the installer restarts it after a successful change, preserving its launch arguments. Otherwise, open your usual Discord shortcut with the Phoenix distribution selected.

To skip the menu:

```sh
curl -fsSL https://raw.githubusercontent.com/jade-gay/flarecord/main/install.sh | bash -s -- install
curl -fsSL https://raw.githubusercontent.com/jade-gay/flarecord/main/install.sh | bash -s -- uninstall
```

You can add the path to `discord-phoenix` after either command. The script downloads the latest [release](https://github.com/jade-gay/flarecord/releases/latest), checks its SHA-256 checksum, and runs the bundled installer. It needs Bash, curl, tar, GNU coreutils, and `setsid` from util-linux. Release binaries require Linux x86-64 with glibc 2.35 or newer. Uninstall restores Phoenix and keeps your Flarecord preferences and add-ons. Rerun the installer after a supported Phoenix update.

## Build

Use stable Rust with Cargo, a C compiler, and a system linker on Linux x86-64. Cargo builds the bundled QuickJS engine through rquickjs. Build both the launcher and its shared library, then keep them in the same directory when moving or packaging them.

```sh
cargo build --release --locked
```

The output files are `target/release/flarecord` and `target/release/libflarecord.so`. Discord Phoenix must be installed separately.

## Install into Discord Phoenix

Quit Discord and run this once for the installed Phoenix build.

```sh
target/release/flarecord install
```

Flarecord patches Phoenix’s executable on disk using the built-in installer. The same Discord shortcut loads Flarecord whenever Discord starts Phoenix. The launcher must be configured to use the Phoenix distribution. Open Discord as usual, then open **Flarecord** in User Settings.

By default, install and uninstall target the newest versioned Phoenix under `$XDG_CONFIG_HOME/discord` or `~/.config/discord`. You can also pass a path to `bin/discord-phoenix`. Installation supports Phoenix `2.0.101321` and `2.0.101652`. It keeps the original executable and a copy of the Flarecord library in a `.flarecord` directory beside the executable.

Run `target/release/flarecord install` again to update Flarecord after rebuilding it, or to patch a supported Phoenix version after Discord installs it. Quit Discord before updating or removing the patch.

```sh
target/release/flarecord uninstall
```

Uninstall restores the backed-up executable and keeps your Flarecord preferences and add-ons.

## Manual launch and themed copies

Use `--installed` to find the newest versioned Phoenix installation under `$XDG_CONFIG_HOME/discord` or `~/.config/discord` on each launch. Supply a six-digit RGB hex color. The `#` prefix is optional.

```sh
target/release/flarecord launch --installed '#28384a'
```

Flarecord locates and validates the embedded Mana palette and colors the base backgrounds and native dialog surfaces in all four built-in appearances. The change applies in memory before Phoenix reads the palette. For a separate Phoenix installation, pass its executable path in place of `--installed`. Quit and relaunch through Flarecord to change a color passed on the command line.

To create a themed executable for offline inspection or separate use, provide a new output path. Keep the copy beside the original so it can find Phoenix's libraries. The command refuses to overwrite an existing file.

```sh
phoenix=/path/to/discord-phoenix
target/release/flarecord "$phoenix" "${phoenix}-flarecord" '#28384a'
```

The launcher needs `libflarecord.so` at a path without whitespace or colons. On a newer build, startup theming continues when the palette still passes validation. Flarecord reports native features that need a verified build profile. If the palette format also changes, launch mode uses Discord’s default colors. When Block Telemetry is enabled, the launcher requires a supported transport hook before starting Discord.

### Plugins, themes, and updates

Installed mode loads your saved theme and enables the Flarecord category in User Settings. For manual launches, the equivalent command is

```sh
FLARECORD_SETTINGS_PREVIEW=1 target/release/flarecord launch --installed --saved-theme
```

Scroll down the Plugins and Themes tabs to browse the full lists.

The **Updater** tab shows the installed Flarecord version and checks the latest stable [GitHub release](https://github.com/jade-gay/flarecord/releases/latest) at startup and every 30 minutes. **Refresh** checks immediately. When a newer release is available, **Download and install update** downloads the Linux archive and verifies its SHA-256 checksum, then runs its installer against this Phoenix copy. Discord restarts after installation with the same launch arguments. Failed downloads, checksum checks, or installations leave Discord running and show an error. In-app installation requires installed mode; manual preload launches can check releases but should update using the installer. The updater uses the same command-line download tools as the shell installer.

After installing a new version, a floating **What’s new** dialog opens inside Discord when the main workspace loads. It shows that version’s [update log](CHANGELOG.md). Close it with **Got it**, the close button, Escape, or a click outside; Flarecord saves the version so it stays dismissed on later launches. **View update log** in the Updater tab reopens it. The first installation also shows the dialog.

- **Plugins** lists the built-in plugins and any locally installed JavaScript plugins. Use the status dropdown to show all, enabled, or disabled plugins.
- Turn on **Hide Composer Buttons** under **Plugins** to hide the Nitro gift, GIF, sticker, emoji, and Apps & Commands buttons. Use the plugin’s gear icon to choose which buttons to hide. The main switch and each option apply immediately and are saved for the next launch. The message field, attachment menu, and send controls stay available.
- Turn on **Block Telemetry** under **Plugins**, then restart Discord. It blocks Discord’s `/science` analytics and `/metrics/v2` client metrics requests and disables Phoenix’s automatic crash reports. The saved choice applies in installed mode and manual launches. Turning it off also requires a restart.
- Turn on **OnePingPerDM** under **Plugins** to hear one message sound per unread conversation. Read the conversation to hear the next message again. The gear menu has separate switches for direct and group DMs, plus exceptions for direct @mentions and group @everyone or @here. Changes apply immediately and the saved options work without the Settings preview. [Vencord’s OnePingPerDM](https://vencord.dev/plugins/OnePingPerDM)
- Turn on **NotificationVolume** under **Plugins** and open its gear menu. The **Notification volume** slider ranges from 0% (silent) to 100% (Discord’s normal volume), with 100% as the default. It scales message alerts, call sounds, mute and unmute cues, and other built-in effects. Voice chat and media keep their own volume controls. Changes apply to subsequent sounds and are saved for launch with or without the Settings preview. [Vencord’s NotificationVolume](https://vencord.dev/plugins/NotificationVolume)
- Turn on **VolumeMultiplier** under **Plugins** and open its gear menu. The **Volume multiplier** slider ranges from 1× to 5× in half steps, defaulting to 2×. It multiplies the native user voice and screenshare volume limit: 2× raises 200% to 400%, and 5× raises it to 1000%. Context-menu sliders and the screenshare toolbar apply changes live; the multiplier is saved for relaunch. Expanding the range does not change a selected volume until you adjust its slider. Disabling restores the normal slider range without resetting audio levels already selected in Phoenix. [Vencord’s VolumeBooster](https://vencord.dev/plugins/VolumeBooster)
- Turn on **MessageClickActions** under **Plugins** to hold Backspace and click to delete, double-click your own messages to edit, or double-click someone else’s message to reply. The gear menu has the same four switches as Vencord. Delete, edit, and reply are on by default. Turn on **Only do double click actions when shift/ctrl is held** to require Shift or Ctrl. With that switch off, Shift-double-click replies without mentioning the author. Changes apply immediately and are saved for the next launch. [Vencord’s MessageClickActions](https://vencord.dev/plugins/MessageClickActions)
- Turn on **DisableCallIdle** under **Plugins** to stay in solo DM calls and prevent automatic server AFK moves and idle disconnects. It applies live. After turning it off, rejoin your call to restore timers that were already canceled. [Vencord’s DisableCallIdle](https://vencord.dev/plugins/DisableCallIdle)
- Turn on **CallTimer** under **Plugins** to see your elapsed call time in the bottom-left voice panel, below the channel or DM name, in small green text. The timer advances every second and displays a duration such as **1m 23s**. [Vencord’s CallTimer](https://vencord.dev/plugins/CallTimer)
- Turn on **LinkReplacer** under **Plugins** and open its gear menu to set one **Custom site**. The default is `fxtwitter.com`; enter another domain such as `hellokitty123.com` to use it instead. An `x.com` link keeps its path and query when the domain changes. Links you send are changed before Discord receives the message, so others see the replacement. Newly received links are changed only in your client. For local embeds, Flarecord asks Discord's unfurler for the custom URL using the current signed-in session, then draws its returned card. If that request is unavailable, it falls back to public site metadata, which may look different. The session authorization stays in memory and is sent only to Discord's fixed unfurler endpoint; it is not logged or saved. Existing messages loaded from history are not rewritten. The saved site and switch apply live.
- Turn on **ClearURLs** under **Plugins** to remove tracking parameters and matching path fragments from links in messages you send or edit. It uses a bundled [ClearURLs Rules](https://github.com/ClearURLs/Rules) snapshot (LGPL-3.0) immediately and refreshes the rules from the same source in the background. The switch applies live. When LinkReplacer is also enabled, ClearURLs cleans the URL first. [Vencord’s ClearURLs](https://vencord.dev/plugins/ClearURLs)
- **Themes** includes bundled **Catppuccin Macchiato**, plus local themes. Macchiato is a native color port with 14 official Catppuccin accent colors (Mauve by default) covering 430 palette tokens for backgrounds, text, icons, controls, mentions, status, and code colors. No separate download is needed. Open Macchiato’s **Settings** to choose an **Accent color** from the dropdown. Notification badges and notification feedback backgrounds and icons use the selected accent too. Open a theme’s **Settings** to blend it with Discord’s original palette at 50%. Selection, accent changes, and blending apply immediately in saved theme mode. Turn off the active theme to restore Discord’s default palette. Flarecord remembers your selection for the next launch.

The gear icon on an add-on card opens its settings dialog. Use the close button, Escape, or the dimmed backdrop to close it.

Add files to `$XDG_CONFIG_HOME/flarecord/plugins/` or `$XDG_CONFIG_HOME/flarecord/themes/`. The default configuration directory is `~/.config/flarecord/`. On the Themes page, **Open Themes Folder** creates the themes directory if needed and opens it in your desktop file manager using `xdg-open`. After adding or editing theme files, click **Load Missing Themes** to refresh the list and reapply the selected theme. Changes apply immediately in saved theme mode. Reopening a tab also discovers new files.

A theme file contains a single `:root` block with six-digit hex RGB values for supported Mana color tokens. All 752 [verified token names](src/palette/tokens.rs) from the supported Phoenix builds are accepted, prefixed with `--`. See [Catppuccin Macchiato](addons/themes/catppuccin-macchiato.theme.css) for a complete theme example. Unspecified tokens keep Discord’s colors, and overrides preserve each native token’s opacity. Startup edits include matching entries in Phoenix’s sparse high-contrast maps. The base background tokens are `--background-base-low`, `--background-base-lower`, and `--background-base-lowest`. You can also set `--modal-background` and `--modal-footer-background`. The dialog uses the first defined base background in that order when its own color is omitted. The footer defaults to the dialog color. These two tokens are shared by native Phoenix dialogs. The parser reports unsupported syntax on the theme card. Browser theme files, `@import`, `var()`, selectors other than `:root`, and layout or font rules are not supported. Full CSS-level styling is a longer-term goal that requires a native styling architecture beyond palette overrides.

The Plugins and Themes pages inherit the surrounding Discord background. Their cards and filter use shades of the active theme’s base color.

A local `.plugin.js` file starts with a JSON manifest in a `/* flarecord ... */` comment. API version 1 supports one action, optional Boolean settings, and an optional author name. The script registers the action with `flarecord.registerAction`. Its callback receives the settings and returns a message in the plugin’s settings dialog. Flarecord reads manifests without executing JavaScript and runs the script in a fresh, resource-limited QuickJS context when an enabled action is clicked. The API exposes no filesystem, network, or Discord account access.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked
bash -n install.sh
python3 tests/test_installer.py
```

The automated tests cover palette discovery and edits, full-palette RGB and opacity preservation, Macchiato parsing and blending, theme parsing, plugin actions and time limits, sound settings, sidebar navigation, GitHub release selection, checksum rejection, and update/restart ordering. They run without Discord. Offline client checks on both supported builds covered startup, hook installation, and construction of the Plugins catalog. Macchiato passed offline startup and signed-out first-frame checks on both builds at full strength, 50% blend, and stock defaults. All 752 native color lookups were verified; install, reinstall, and uninstall restored both disposable executables byte for byte. Signed-in visual coverage, live theme switching, and high-contrast or color-filter interactions still need verification. Test the installer on a disposable client tree. Start Phoenix through the stock launcher, then uninstall and compare the restored executable with the original. To verify signed-in behavior, open all three Flarecord tabs, check updater status and refresh, try live theme changes, and test the built-in plugin controls and sounds. Keep client binaries, account data, and local reference checkouts out of the repository.

The release workflow builds and checks the Linux binaries on Ubuntu 22.04. A manual workflow run produces a downloadable archive and checksum without publishing. Pushing a version tag such as `v0.1.0` publishes those files as a GitHub release for the curl installer.

## License

Flarecord is licensed under the [GNU General Public License, version 3 only](LICENSE).
