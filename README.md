# Crosshair

A lightweight, customizable crosshair overlay for **Windows** and **Linux**.

<p align="center">
  <img src="docs/images/settings-general.png" alt="Crosshair general settings" width="48%">
  <img src="docs/images/settings-appearance.png" alt="Crosshair appearance settings and live preview" width="48%">
</p>

## Install

### Windows 10/11 (64-bit)

1. [Download Crosshair for Windows](https://github.com/Roaring1/Crosshair/releases/latest/download/Crosshair-Windows-x64.zip).
2. Extract the ZIP file.
3. Open PowerShell in the extracted folder and run:

   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\Install-Crosshair.ps1
   ```

No administrator rights, Python or Rust installation is needed. Open **Crosshair** from the Start Menu.

### Linux (Fedora / Nobara)

Install Rust from [rustup.rs](https://rustup.rs/) and the native build libraries:

```bash
sudo dnf install gcc pkgconf-pkg-config fontconfig-devel wayland-devel libxkbcommon-devel libX11-devel libXext-devel
```

Then build and install:

```bash
git clone https://github.com/Roaring1/Crosshair.git
cd Crosshair
cargo build --locked --release --features settings-ui --bins
./target/release/crosshair --install
```

Open **Crosshair** from your application menu. Other Linux distributions need the equivalent Wayland, X11, xkbcommon and Fontconfig development packages.

## Customize

Choose a dot, cross, X, plus or ring, then adjust its color, size, opacity, outline, shadow and monitor. Settings includes a live preview.

On Linux, open Settings with `crosshair --config`. For command-line options, run `crosshair --help`.
