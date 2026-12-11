# Walltilted

A lightweight Wayland wallpaper picker with an animated carousel, written in Rust and inspired by [Wallfliper](https://github.com/Roberth-Souza/wallfliper). Walltilted uses Noctalia to apply wallpapers and render transitions.

## Requirements

- A Wayland compositor supporting `wlr-layer-shell` and EGL/OpenGL ES 2
- Noctalia Shell v5, running with the `noctalia` command available in `PATH`

## Run with Nix

The default flake package downloads the prebuilt release for x86_64 or aarch64; Nix supplies the required libraries. To build from source instead, use `nix build .#walltilted-source`.
For development, `nix develop` provides Rust and the system libraries needed to build the current source tree.

```sh
nix run .
```

Or add this flake to a Home Manager configuration and import its module:

```nix
inputs.walltilted.url = "github:mag7ster/walltilted";
# Add inputs.walltilted.homeManagerModules.default to your Home Manager modules.
```

```nix
programs.walltilted = {
  enable = true;
  settings = {
    wallpaper_dir = "/home/user/Pictures/wallpapers";
    # monitor = "DP-1"; # Display the picker on this monitor.
    # card_width = 180;
    # animation_ms = 380;
  };
};
```

Without Home Manager, configure the same settings in `~/.config/walltilted/config.toml` (or `$XDG_CONFIG_HOME/walltilted/config.toml`). The default wallpaper directory is `~/Pictures/wallpapers`. PNG, JPEG and WebP files are supported; subdirectories are not scanned. Thumbnails are cached under `$XDG_CACHE_HOME/walltilted` (default: `~/.cache/walltilted`).

## Controls

- Left/Right or `h`/`l`: browse; hold an arrow key to scroll quickly.
- Horizontal touchpad scroll or mouse wheel: browse.
- `/`: search; Enter confirms the search or applies the selected wallpaper. Space also applies the wallpaper when not searching.
- Escape: cancel search or close with an animation; click a card to select it, double-click to apply.

Wallpapers are applied through Noctalia; configure wallpaper transitions there.

## Linux release archives

Download the archive for your architecture from GitHub Releases and extract it. Move `walltilted` to a directory in your `PATH`, such as `~/.local/bin`:

```sh
install -Dm755 walltilted ~/.local/bin/walltilted
```

The release binaries are built on Ubuntu 22.04 and dynamically link to system libraries, including Wayland and xkbcommon. An EGL/OpenGL ES implementation and Noctalia must also be installed. The binary requires a compatible glibc; it is not a standalone bundle.
