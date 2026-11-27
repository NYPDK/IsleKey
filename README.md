# IsleKey

One-click AES-256 key extractor and static `.usmap` generator for **The Isle** (Linux and Windows).

![IsleKey](assets/screenshot.png)

## Download

Grab the latest portable build from [Releases](https://github.com/NYPDK/IsleKey/releases/latest):
- **Linux:** `IsleKey-x86_64.AppImage`
- **Windows:** `IsleKey-x86_64.exe`

Both are single-file executables with `usmapgen` bundled inside.

## Usage

1. Run **IsleKey** (auto-detects your Steam install of The Isle).
2. Click **Generate** (or press `Ctrl+Enter`).
3. Find the generated files in `output/`:
   - `TheIsle_UE5.6.0.usmap` (Zstd `.usmap` mappings)
   - `aes_key.txt` (SHA-1 verified AES-256 key)
   - `keys_and_mappings.json` (metadata summary)

## Build from Source

Requires [Rust](https://rustup.rs) and [UsmapGen](https://github.com/Ka1serM/UsmapGen) placed at `tools/usmapgen` (Linux) or `tools/usmapgen.exe` (Windows).

```bash
# Linux
cargo build --release

# Windows
cargo build --release --target x86_64-pc-windows-gnu
```

## License

MIT. Uses [Ka1serM/UsmapGen](https://github.com/Ka1serM/UsmapGen) for static `.usmap` generation.
