# Teka CLI

[![crates.io](https://img.shields.io/crates/v/teka-cli)](https://crates.io/crates/teka-cli)
[![docs.rs](https://img.shields.io/docsrs/teka-cli)](https://docs.rs/teka-cli)
[![MSRV](https://img.shields.io/crates/msrv/teka-cli)](https://crates.io/crates/teka-cli)
[![downloads](https://img.shields.io/crates/d/teka-cli)](https://crates.io/crates/teka-cli)
[![license](https://img.shields.io/crates/l/teka-cli)](LICENSE)
[![dependencies](https://deps.rs/crate/teka-cli/latest/status.svg)](https://deps.rs/crate/teka-cli/latest)

Build app images, manage TPK packages, and deploy to Teka devices. The `teka-cli` package installs the `teka` executable and uses the [`teka`](../teka/README.md) SDK.

## Install

Install the latest GitHub release on Linux x86_64 or Apple Silicon macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/ouster-lidar/teka-sdk/main/install.sh | sh
```

The installer downloads the portable binary, verifies it against the release's `SHA256SUMS`, and runs `teka build init`. It requires a published release with assets for both platforms. Rerun it to upgrade to the latest release.

For CLI development or Linux AArch64, build from the repository root:

```sh
./bootstrap.sh
```

Bootstrap installs Nix if needed and builds Teka from the checkout. Both scripts use `teka build init` to install to `~/.local/bin` when that directory is on `PATH`, otherwise `/usr/local/bin`, and prepare the build environment. Rerun bootstrap after updating your checkout. For a downloaded portable binary, run `./teka-<system> build init`.

For a temporary shell without installing Teka, run `nix develop` at the repository root. If Fish startup configuration puts an older installed Teka first on `PATH`, use `nix develop --command fish --no-config`, or run commands directly with `nix develop --command teka …`.

Install from Cargo with `cargo install teka-cli --version 0.1.0 --locked`. Building requires Rust 1.95 or newer and a C toolchain. On macOS, install the Xcode command line tools. App builds and build-environment commands also require Nix with `nix-command flakes` enabled.

On Windows, install and run the Linux CLI inside WSL 2.

UKI verification requires `sbverify` from `sbsigntool` on Linux or `osslsigncode` on macOS (`brew install osslsigncode`). Put the verifier on `PATH` when verifying a package with a UKI.

Supports Linux x86_64/AArch64 and macOS Apple Silicon. `teka build init` prepares a Linux build VM on macOS when needed.

### NixOS / Home Manager

Add the repository-root flake as an input, following your nixpkgs:

```nix
inputs.teka-sdk = {
  url = "github:ouster-lidar/teka-sdk";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

Then apply `overlays.default` and install `pkgs.teka`:

```nix
nixpkgs.overlays = [ inputs.teka-sdk.overlays.default ];
environment.systemPackages = [ pkgs.teka ]; # Home Manager: home.packages
```

## Use

List the available examples and create an app:

```sh
teka app list --examples
teka app init my-app
```

Use `--example NAME` to choose an example; otherwise, initialization uses the catalog's default. The directory defaults to `.`. Initialization preserves the example's app ID and reports conflicting files without overwriting them. SDK examples use the SDK revision that supplied them.

For the SDK examples, work from the repository root:

```sh
teka box list --discover
teka box list --discover gtw-onx
teka box select
teka box list
teka box status --json
teka app list
teka app build hello-world
teka app deploy --box device hello-world hello-pub
teka app deploy --box http://device.local ./hello-world.tpk
teka tpk pack --manifest manifest.json --member hello-world.raw=hello-world.raw --private-key apps.key --certificate apps.pem --output hello-world.tpk
teka tpk verify hello-world.tpk --trust ./trust
teka tpk inspect hello-world.tpk --verify --trust ./trust
teka tpk stream hello-world.tpk --trust ./trust --member hello-world.raw > hello-world.raw
teka system status --box http://device.local
teka system update ./image.tpk --wait --box http://device.local
teka box forget
```

Omit the app name in a project with exactly one app. Deploy by name to build for the selected box architectures. Nix substitutes cached outputs when available and builds on a cache miss. To distribute an app, copy the `.tpk` path printed by `app build` and deploy the copy from any directory or machine with teka and access to a matching box. Build defaults to `aarch64`. Use `--arch x86_64` for an x86_64 box. Pass app names or package paths in separate invocations.

Select boxes with `--box`, `TEKA_BOX`, or the saved selection, in that order. Repeat `--box` for multiple deployment targets. System commands accept one box.

- `tpk pack` zstd-encodes every payload and signs the manifest with the image signing key and certificate.
- `tpk verify` emits JSON and requires `apps.pem` / `os.pem` certificates under the trust directory.
- `tpk inspect --verify` reports trust as unavailable unless `--trust` is supplied.
- `tpk stream` requires publisher trust and emits authenticated member bytes. Disk input reads the selected member; HTTP(S) input validates the complete transport. Output may precede a late failure; check command success before using output.

`system update --wait` waits for a rebooting update to commit or fail.

Unknown commands run `teka-<name>` from `PATH`; `teka --help` lists plugins.

App builds, deployments, and listings use the nearest app project. Use `--flake DIR` or `TEKA_APPS_FLAKE_ROOT` to select another project.

Rust tools such as `teka-osdev` can flatten `teka_cli::target::BoxOptions` into Clap options. Call `single_target()`, `required_targets()`, or `resolve_targets()` to receive the box ID and connection URL separately. Tools with their own argument parser can call `teka_cli::target::resolve_targets`. The existing URL-only methods are also available. An unsaved IP target has no box ID. Resolution does not discover devices, authenticate, or change selection.

`teka box status [PATTERN…]` reports each matching known device, with a blank line between human reports. Without patterns, it reports all selected devices (or `TEKA_BOX` when set). Patterns match box IDs, hostnames, part numbers, or serial numbers by case-insensitive substring. Use `--box ID_OR_URL` for a single explicit target. Human output starts with `Device list: SOURCE`, identifying the winning flag, environment variable, saved selection, or positional arguments. Each device starts with its box `ID` and a separate `URL`, followed by `Credentials`, `DNS`, `Reachable: true/false`, `Auth`, and addresses. Status never prompts or changes selection. `--json` returns an object keyed by box ID or the IP of an unsaved endpoint, with the canonical URL in each report’s `url` field; duplicate keys are an error and no targets exits 2. Each report includes credential source, reachability, authentication, and system-resolved addresses. JSON uses `reachable` as a boolean, `credentials` for the credential source, `auth` for authentication state, and `dns` for system-resolver state. Authentication and resolver results retain their distinct state strings.

`teka box list` lists known short hostnames offline, with `*` marking each selected deployment target. Add `--discover` to force a fresh network lookup, showing hostnames and available hardware details; discovery reports how many unique devices were found and how many matched the patterns; `--timeout SECONDS` controls the browse duration. `--json` includes each hostname and its full connection URL.

`teka box select` discovers devices and opens a multi-select menu. Use ↑/↓ to move, **Space to toggle each device**, **Enter to confirm**, and **Esc to cancel**. `teka box forget` uses the same menu over known devices, starting with nothing checked. Menus, password prompts, and select/forget messages show short hostnames. Selecting replaces the default deployment target set; forgetting deletes the chosen known records and passwords while retaining the others.

An exact saved box ID selects that box and re-authenticates at its saved URL. Other patterns match case-insensitive substrings and act on every match. Use `teka box select gtw-onx gtw-ona` to select multiple boxes or `teka box forget 123456` to forget a box by serial number. Patterns match hostname, part number, or serial number; forgetting uses saved metadata and works offline. Every select/forget pattern must match before any action starts. List patterns filter output without changing selection: `teka box list --discover gtw-onx`. Explicit HTTP(S) URLs match exactly and can be selected directly without discovery: `teka box select http://device.local http://other.local:8080`.

Bare hostnames supplied through `--box` or `TEKA_BOX` match known full or short hostnames and reuse the saved URL. An explicit URL can include a scheme, port, and base path. Inferred URLs use HTTP, and `.local` uses mDNS. When endpoints share a short hostname, specify one URL to connect. Resolve duplicate saved entries in config before selecting that hostname. Devices sharing a serial number are selected once. Selecting an IP keeps that IP in the connection URL. Teka reuses the ID for a saved endpoint. On first selection, it signs in and reads the hostname directly from the box, which works without DNS.

```sh
teka box select http://192.0.2.10:8080/
teka box status --box teka-123
```

Passwords stay in macOS Keychain or Linux Secret Service under the box ID, which usually comes from the short hostname. Linux requires an unlocked keyring on the local session bus. A saved password is used only with its associated endpoint. Re-select an authenticated box with fresh credentials when its endpoint changes. The first successful login with a legacy URL-based credential migrates it to the box ID. A non-empty `TEKA_PASSWORD` takes precedence and is tried on all selected boxes concurrently before prompting. When prompted for a shared password, press Enter to enter passwords individually.

The config associates each hostname-based box ID with its connection URL in `${XDG_CONFIG_HOME:-~/.config}/teka/config.json`. A bad record is skipped with a warning. Older hostname-based URLs migrate on the next successful edit. Re-select old IP-only entries to save them under the hostname reported by the box.

Known URLs, selected targets, and discovered PN/SN metadata go in `${XDG_CONFIG_HOME:-~/.config}/teka/config.json`. Devices with authentication disabled are retained too. Selecting an empty set clears deployment targets while keeping known devices and saved passwords. If selection fails, the previous target set remains selected.

### Nested plugins

Built-in command groups can opt into the same runtime plugin dispatch using their command path as the executable prefix. The `app` and `build` groups enable this: `teka app <name> ARGS…` runs `teka-app-<name> ARGS…` from `PATH`; `teka build <name>` runs `teka-build-<name>`. Help and completion list plugins under their parent group using the local name. Built-in commands and `help` take precedence. Plugins parse their own arguments, including `--help`.

## Check the build environment

```sh
teka build check
teka build check --full
```

The quick check validates local prerequisites. `--full` also compiles a minimal AArch64 Linux program; add `--verbose` to see Nix logs.

### macOS build VM

On Apple silicon, `teka build init` installs the standalone `teka-build-vm` plugin when no Linux builder is configured. Existing Linux builders take precedence until you explicitly register this VM with `vm init`; `TEKA_BUILD_VM=always` or `never` overrides selection during init. Afterward, Nix configuration selects builders for app builds, build-and-deploy, full build checks, and ordinary `nix build` commands. The host daemon retrieves outputs into its store and creates normal result links without changes to trust or signature settings.

```sh
teka build vm init   # initialize, register the host builder (sudo), and enable the VM service
teka build vm init --reset  # delete VM state and initialize defaults (sudo)
teka build vm start  # wait for SSH using saved settings
teka build vm stop         # disable the service; may interrupt active clients
teka build vm start --cpus 12 --memory 8 --idle-timeout 300  # save settings after stopping
teka build vm ssh          # open a guest shell (may boot the guest)
teka build vm ssh top      # run an interactive guest command
teka build vm btop         # open the bundled resource monitor
teka build vm ssh -T uname -a
teka build vm ssh -T journalctl -f -u nix-daemon  # stream guest Nix daemon logs
teka build vm status       # service activity, guest state, and brief live usage
teka build vm check        # prerequisites, SSH, internet access, and OOM kills; may boot
```

The plugin uses Nixpkgs’ cached Linux guest and vzvm 1.1.0, with gvproxy userspace networking and no GUI. The shared `nixpkgs` input supplies the VM monitor, NixOS module, and guest packages. The module configures idle timeout, console logging, and SSH forwarding through Nix options. Rosetta must already be installed on the Mac (`softwareupdate --install-rosetta --agree-to-license`). Keys, the sparse 64 GiB data disk, and logs live in `${XDG_DATA_HOME:-~/.local/share}/teka-build-vm`. The `runtime` out-link retains the runtime as a Nix GC root. SSH listens on localhost port 31023. A unique host key stays in the private state directory; init/reset updates the CLI and system builder pins automatically.

gvproxy carries guest TCP/UDP traffic and DNS through the Mac over a private Unix socket, supporting VPNs that block native VM NAT. It stays idle between guest boots and exits with the runner. No privileged helper or proxy settings are required. External ICMP/ping is unsupported.

The user LaunchAgent at `~/Library/LaunchAgents/com.teka.build-vm.plist` runs the runtime in the foreground, starts after GUI login, and restarts it after a failure. `init` installs/enables it; `start` enables/loads it; `stop` disables/unloads it, including for future logins. Explicit stop can interrupt builds and SSH sessions. Idle shutdown releases guest resources while leaving the service listening for new connections. SSH, btop, checks, and Nix builder connections may wake an idle guest; they do not enable an explicitly stopped service.

`start` always connects to the guest and waits for SSH readiness before succeeding, including when the service is already running. It reports connection time, including any cold boot. `--idle-timeout SECONDS` selects on-demand shutdown after 1–604800 seconds without forwarded connections; `0` keeps the guest on until stopped. On-demand guests boot again on the next connection.

The first `init` or `start` saves defaults in `config.json`: host logical CPUs minus two (at least one), half the host RAM, and a 1800-second idle timeout. Later starts and ordinary `init` reuse these values; supplied `--cpus`, `--memory`, and `--idle-timeout` arguments replace only their own settings. Bare memory values mean GiB; integer MiB/GiB suffixes are also accepted. CPU/RAM allocations cannot exceed host capacity. Stop the service before changing settings or updating its runtime; repeated starts with unchanged settings do not restart it.

Settings are validated before saving. If preparation or startup fails while stopped, valid requested settings remain saved for a plain `start` retry. Old `resources.json` and `launch.json` files are ignored.

`vm init` registers a system builder in `/etc/nix/teka-build-vm.conf`, installs a root-only SSH identity, and restarts the daemon through sudo. It sets the host daemon's `build-poll-interval` to one second instead of Nix's five-second default so postponed remote builds retry promptly. Rerun `vm init` to update existing registrations. Initialization verifies that Nix loads the registration before reporting success. Existing builders are preserved; declaratively managed Nix configuration must use its system options.

`vm init --reset` stops and disables the service, waits for its process to exit, and removes the entire VM state directory and old LaunchAgent. It then creates fresh SSH keys and a new disk, restores default CPU/RAM and the 1800s on-demand policy, updates the system builder credentials through sudo, and enables the service at login. This deletes the old VM's writable store, logs, and saved settings, including invalid configuration. Normal `init` preserves existing state. If runtime setup or registration fails after deletion, the service stays disabled; retry `vm init` to finish setup.

Nix builds embed the resolved Nixpkgs input revision in the CLI; direct Cargo builds use the package-local `src/fallback-pins.json`. After updating the root `flake.lock`, run `python3 crates/teka-cli/update-pins.py` from the repository root and commit the refreshed pins. Rebuild or upgrade Teka, then stop the VM service. The next start or `vm init` updates the runtime and store image while preserving the writable disk. To debug startup, inspect `~/.local/share/teka-build-vm/vm.log` and `vm/console.log` under the same data directory.

`vm ssh` forwards SSH options and commands and returns the SSH exit status. Its handshake timeout allows cold boot. It allocates a TTY when stdin and stdout are terminals; use `-T` to disable or `-t`/`-tt` to request one. `vm btop` opens the monitor bundled with the guest's Nixpkgs pin without runtime package downloads. The monitor is also on the guest PATH, so `vm ssh btop` and plain `btop` in the guest shell work.

`status` reports login enablement and launchd service activity, then inspects the monitor's launchd PID domain for a running Virtualization helper. Waiting guests are left alone; active helpers trigger one SSH request for uptime, load, CPUs, RAM usage excluding reclaimable cache, and disk usage. The SSH handshake timeout is two seconds and the entire request is limited to five seconds. Missing or unrecognized process information is reported as unknown; failed guest requests show details as unavailable. Status never enables or reconfigures the service. Helper presence is a best-effort activity signal: a guest shutting down between inspection and SSH can wake again. Use `vm btop` or SSH for further guest diagnostics. `check` explicitly probes connectivity and may boot an on-demand VM; it verifies credentials, system builder registration, SSH, and the guest Nix daemon. Check results include inline failure reasons and SSH connection time; faults or a stopped service return failure.

When live status metrics are unavailable, `status` shows saved CPU/RAM allocation, idle timeout, and disk capacity from local state. Missing or unreadable settings do not hide available disk capacity. Resource sizes use explicit binary units (`KiB`, `MiB`, `GiB`), scaled to at most one decimal place. Configured RAM and disk capacity can exceed the guest's usable totals.

`check` reports available RAM, swap capacity, and kernel OOM kills since boot. OOM kills or unreadable counters return failure, even after memory recovers. Direct `systemd-oomd` kills are not counted. Inspect victims with `teka build vm ssh journalctl -k -b0 --no-pager -g 'Killed process'`.

`check` also verifies DNS resolution and HTTPS access to `https://cache.nixos.org/nix-cache-info` from inside the guest, including certificate validation. DNS has a five-second deadline; HTTPS has a ten-second transfer limit and a fifteen-second SSH deadline. Failures return a nonzero exit status and point to host internet access and the VM log. A cache outage or certificate problem can also fail the HTTPS check; inspect the reported error.

Normal builds should fit in RAM. A separate sparse 8 GiB disk at `vm/swap.img` provides swap so high-concurrency memory peaks can slow down instead of triggering OOM kills, without reducing build concurrency. It preserves store capacity and consumes host disk space as written. RAM plus swap remains finite. After rebuilding or upgrading Teka, stop/start the VM to activate it; no reset is needed. Rebooting clears OOM counts, not the underlying memory demand.

## Shell completion

`teka completion [bash|fish|zsh]` prints completion code. Without an argument, it detects the invoking shell, then falls back to `$SHELL`. If neither identifies a supported shell, pass one explicitly.

Load completion once per shell. Run the same line again after updating Teka or adding or removing plugins to refresh the snapshot.

```bash
# Bash: add to ~/.bashrc
eval "$(teka completion)"

# Zsh: add to ~/.zshrc
eval "$(teka completion)"
```

```fish
# Fish: put this line in ~/.config/fish/completions/teka.fish
teka completion | source
```

Nix packages include completion loaders for all three shells. Enable your shell's completion support in NixOS or Home Manager to load them. They discover plugins when loaded, including plugins installed after Teka was built. For bootstrap/Cargo installs or `nix develop`, use the activation lines above.

Completion covers built-in commands, flags, architecture choices, paths, and plugin names. App IDs and device addresses are not suggested. Generation does not run plugins, evaluate Nix flakes, or contact devices.

### Plugin completion metadata

A plugin can supply a `teka-<name>.completion.json` file beside its executable on `PATH`:

```json
{
  "version": 1,
  "about": "Example plugin",
  "options": [
    { "long": "verbose", "short": "v", "help": "Show more detail" },
    { "long": "format", "value": { "choices": ["json", "text"] } },
    { "long": "output", "value": { "hint": "file" } }
  ]
}
```

The optional `about` field also supplies its description in the parent command's help; plugins without a description show “External plugin.” Nested plugins use the full executable name for their sidecar, such as `teka-app-test.completion.json`.

Options require `long`, `short`, or both, without leading dashes. Without `value`, an option is a boolean flag; `value` makes it take one argument. A value may provide nonempty `choices`, a `file` or `directory` hint, or neither. Set `value.optional` to `true` for an optional argument. Choices and hints cannot be combined. `options` defaults to an empty list; `about` and option `help` are optional. Positional metadata is not supported.

Nested commands use `subcommands`, an optional list of objects with `name`, optional `about`, `options`, and further `subcommands`. Child names follow the plugin-name restrictions and must be unique within their parent; `help` is reserved. For example, `"subcommands": [{"name": "build", "options": [{"long": "verbose"}]}]` adds completion for `teka <plugin> build --verbose`.

Plugin names, long flags, and choices must start with an ASCII letter or digit and contain only ASCII letters, digits, hyphens, or underscores. Plugin names cannot contain `__subcmd__`, which the Bash generator reserves. Short flags must be one ASCII letter or digit. Duplicate flags and `--help`/`-h` are reserved. Unknown metadata fields are rejected. These constraints keep generated shell code safe; plugin names outside this format are omitted from completion but remain dispatchable.

The first executable on `PATH` wins, and its directory supplies the metadata. Built-ins and `help` take precedence over plugins. Missing, unreadable, invalid, unsupported-version, or oversized metadata (over 64 KiB) falls back to plugin-name completion without failing generation. Sidecars must be regular files; symlinks to regular files are supported.

## Develop

For Rust changes under `crates/teka-cli/`, run from the repository root:

```sh
nix flake check
nix develop -c cargo test -p teka-cli
nix develop -c cargo run -p teka-cli -- --help
```

Build downloadable binaries for the current platform from the repository root with `nix build .#teka.dist`. The `result/` directory contains the executable and `SHA256SUMS`.

`nix run .#test-build-init` tests installation and AArch64 Linux compilation in a fresh Ubuntu VM on x86_64 Linux or an ARM macOS guest on Apple Silicon, streaming guest output and build logs. On macOS, a software-emulated Linux builder runs inside the Tart guest without nested hardware virtualization. See the [test spec](../../specs/installer-test.md).

Agent implementation requirements live in [specs/teka-cli.md](../../specs/teka-cli.md). See the [developer guide](../../docs/developer-guide.md) for app workflows.
