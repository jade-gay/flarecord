# Flarecord

Flarecord is an independently developed client mod for Discord Phoenix. The current prototype supports the Linux x86-64 build of Discord Phoenix `2.0.101321` and includes themes, JavaScript action plugins, and built-in plugins for hiding message composer buttons and blocking telemetry.

## Build

Use stable Rust with Cargo, a C compiler, and a system linker on Linux x86-64. Cargo builds the bundled QuickJS engine through rquickjs. Build both the launcher and its shared library, then keep them in the same directory when moving or packaging them.

```sh
cargo build --release --locked
```

The output files are `target/release/flarecord` and `target/release/libflarecord.so`. Discord Phoenix must be installed separately.

## Use

Point `phoenix` at your installed `discord-phoenix` executable and supply a six-digit RGB hex color. The `#` prefix is optional.

```sh
phoenix=/path/to/discord-phoenix
target/release/flarecord launch "$phoenix" '#28384a'
```

Flarecord checks the Phoenix build ID and applies the color to the base backgrounds and native dialog surfaces in all four built-in appearances. The change applies in memory before Phoenix reads the palette. Quit and relaunch through Flarecord to change the color again.

To create a themed executable for offline inspection or separate use, provide a new output path. Keep the copy beside the original so it can find Phoenix's libraries. The command refuses to overwrite an existing file.

```sh
target/release/flarecord "$phoenix" "${phoenix}-flarecord" '#28384a'
```

The launcher needs `libflarecord.so` at a path without whitespace or colons. A Phoenix update can change the build ID or palette layout and require a Flarecord update.

### Plugins and themes

Launch with the Settings preview and saved theme mode. Then open the **Flarecord** category in User Settings.

```sh
FLARECORD_SETTINGS_PREVIEW=1 target/release/flarecord launch "$phoenix" --saved-theme
```

Scroll down the Plugins and Themes tabs to browse the full lists.

- **Plugins** lists local plugins. Use the status dropdown to show all, enabled, or disabled plugins. Turn on **Focus Prompt** and open its **Settings** to choose a brief reminder or run **Show reminder**. Disabling the plugin removes its action immediately.
- Turn on **Hide Composer Buttons** under **Plugins** to hide the Nitro gift, GIF, sticker, emoji, and Apps & Commands buttons. Use the plugin’s gear icon to choose which buttons to hide. The main switch and each option apply immediately and are saved for the next launch. The message field, attachment menu, and send controls stay available.
- Turn on **Block Telemetry** under **Plugins**, then quit Discord and relaunch through Flarecord. It blocks Discord’s `/science` analytics and `/metrics/v2` client metrics requests and disables Phoenix’s automatic crash reports. The saved choice applies with or without the Settings preview. Turning it off also requires a relaunch.
- **Themes** lists local themes. Turn on **Blue Hour** for three slate-blue backgrounds. Open its **Settings** to blend the theme with Discord’s original palette at 50%. Selection, blending, and **Use Discord Default** apply immediately in saved theme mode. Flarecord remembers your selection for the next launch.

The gear icon on an add-on card opens its settings dialog. Use the close button, Escape, or the dimmed backdrop to close it.

Add files to `$XDG_CONFIG_HOME/flarecord/plugins/` or `$XDG_CONFIG_HOME/flarecord/themes/`. The default configuration directory is `~/.config/flarecord/`. Reopen the tab to pick up file changes. To apply edits to an active theme file, toggle the theme off and on. Focus Prompt, Hide Composer Buttons, Block Telemetry, and Blue Hour are included in the build.

A [theme file](addons/themes/blue-hour.theme.css) contains a single `:root` block with hex RGB values for `--background-base-low`, `--background-base-lower`, and `--background-base-lowest`. You can also set `--modal-background` and `--modal-footer-background`. The dialog uses the first defined base background in that order when its own color is omitted. The footer defaults to the dialog color. These two tokens are shared by native Phoenix dialogs. The parser reports unsupported syntax on the theme card.

The Plugins and Themes pages inherit the surrounding Discord background. Their cards and filter use shades of the active theme’s base color.

A [plugin file](addons/plugins/focus-prompt.plugin.js) starts with a JSON manifest in a `/* flarecord ... */` comment. API version 1 supports one action, optional Boolean settings, and an optional author name. The script registers the action with `flarecord.registerAction`. Its callback receives the settings and returns a message in the plugin’s settings dialog. Flarecord reads manifests without executing JavaScript and runs the script in a fresh, resource-limited QuickJS context when an enabled action is clicked. The API exposes no filesystem, network, or Discord account access.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked
```

The automated tests cover palette data, theme parsing, plugin actions and time limits, and sidebar navigation. They run without Discord. For a client check, launch the supported build with a test color and inspect the signed-in workspace. Verify the installed executable still has the same checksum afterward. Keep client binaries, account data, and local reference checkouts out of the repository.

## License

Flarecord is licensed under the [GNU General Public License, version 3 only](LICENSE).
