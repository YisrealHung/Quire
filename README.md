# Quire

A PDF parser, rasterizer, CLI inspector, and desktop viewer written in Rust without C/C++ PDF library bindings (no PDFium, MuPDF, or Poppler). The engine started from a small subset of the PDF spec and grows as real files turn up missing operators or quirks.

## Building and running

Requires a Rust toolchain supporting the 2024 edition (`rustc 1.92+`; tested on `1.94.1`).

### Desktop viewer

```powershell
cargo run --release -p quire-app

# open the built-in test document
cargo run --release -p quire-app -- --sample

# open a specific file
cargo run --release -p quire-app -- path\to\file.pdf
```

### CLI

```powershell
# inspect metadata, resources, encryption flag, and unsupported features on page 1
cargo run -p quire-cli -- inspect path\to\file.pdf

# also print decoded content stream operators
cargo run -p quire-cli -- inspect path\to\file.pdf --page 1 --dump-stream

# render a page to PNG
cargo run -p quire-cli -- render path\to\file.pdf --page 1 --dpi 150 -o out.png

# generate the built-in sample PDF
cargo run -p quire-cli -- gen-sample sample.pdf
```

## Shortcuts

| Key | Action |
| --- | --- |
| `Left` / `PageUp` | Previous page |
| `Right` / `PageDown` | Next page |
| `Ctrl+O` | Open PDF |
| `Ctrl+B` | Toggle sidebar (thumbnails / inspector) |
| `Ctrl++` / `Ctrl+=` | Zoom in |
| `Ctrl+-` | Zoom out |
| `Ctrl+0` | Reset zoom to 100% |

You can also drag a `.pdf` file onto the window to open it.

## Workspace layout

- `crates/quire-engine` — PDF lexer/parser, xref & `/ObjStm` loader, stream decoders, font/CMap handling, content-stream VM backed by `tiny-skia`, annotation/shading rendering, diagnostics collector, and a background `RenderWorker` with an LRU cache.
- `crates/quire-cli` — Command-line wrapper with `inspect`, `render`, and `gen-sample`.
- `crates/quire-app` — Desktop UI built with `iced 0.14` and `rfd` (light/dark themes, lazy thumbnail sidebar, live per-page inspector panel).

## What works

- **Container & streams:** classic `xref` tables, incremental `/Prev` chains, hybrid `/XRefStm`, PDF 1.5+ cross-reference streams, `/ObjStm` object streams, basic xref recovery for damaged files, and `FlateDecode` (with PNG and TIFF predictors), `LZWDecode`, `RunLengthDecode`, `ASCIIHexDecode`, `ASCII85Decode`, and CCITT Group 4 fax streams (`fax`).
- **Graphics & color:** graphics state stack (`q`/`Q`), CTM transforms (`cm`), paths and fill/stroke rules, winding/even-odd clipping masks (`W`/`W*`), `ExtGState` alpha and blend modes (`gs`), DeviceGray/RGB/CMYK and basic `ICCBased`/`Indexed` color spaces, axial (Type 2) and radial (Type 3) shadings (`sh`), and `PatternType 2` shading patterns (`scn`/`SCN`) with Functions Type 0, 2, and 3.
- **Text & fonts:** `BT`/`ET` text state and positioning operators (`Tc`/`Tw`/`Tz`/`TL`/`Tf`/`Tr`/`Ts`/`Td`/`TD`/`Tm`/`T*`/`Tj`/`TJ`/`'`/`"`), `ToUnicode` CMaps (`bfchar`/`bfrange`), `WinAnsi`/`MacRoman`/`Standard` encodings with `/Differences` and core Adobe Glyph List names, embedded TrueType/OpenType outlines via `ttf-parser` (including symbolic `(3, 0)` and MacRoman `(1, 0)` subtables), `CIDFontType2` with `/CIDToGIDMap`, legacy GB18030 PDF font names, predefined CJK CMaps via `encoding_rs`, and Windows system font fallback (Latin and CJK).
- **Images & annotations:** `Do` Form XObjects (with `/Matrix`, `/BBox`, nested `/Resources`) and Image XObjects (`DCTDecode` JPEG including Adobe APP14 CMYK handling via `zune-jpeg`, `JPXDecode` via `hayro-jpeg2000`, raw/compressed Gray/RGB/CMYK/Indexed, `/ImageMask`, and `/SMask`), plus `/Annots` normal appearances (`/AP /N`) and border fallbacks (`/BS`, `/Border`, `/C`).
- **Diagnostics:** unknown operators and unsupported features do not abort rendering; they are counted and shown by frequency in `quire-cli inspect` and the viewer's Inspector tab, along with `/Encrypt` flags and missing glyphs.

## Known limitations

- CCITT Group 3 (`/K 0`, `/K 1`) fax streams without a leading EOL marker are not decoded cleanly yet (Group 4 `/K -1` works).
- `JBIG2Decode` image streams are skipped and logged.
- Embedded bare Type1 / CFF math and symbol fonts (e.g., `CMSY` in TeX PDFs) are not parsed; missing glyphs are reported in the inspector.
- Encrypted PDFs are flagged (`Encrypted: yes`), but `/Encrypt` content decryption (RC4/AES) is not implemented.
- No text selection, search, outline/bookmarks panel, or multi-tab support yet.
- System fallback font lookup currently reads from `C:\Windows\Fonts\`.

## Testing

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The workspace currently has 20 unit/integration tests covering parsing, filters, xref loading, transforms, fonts/CMaps, clipping, alpha blending, XObjects, annotations, shading/patterns, encryption detection, LRU caching, and viewer state. In manual checks against 16 sample PDFs (one built-in and 15 from W3C and Mozilla `pdf.js`), 15 rendered as expected and 1 (`ccitt_EndOfBlock_false.pdf`) rendered partially on its Group 3 streams, at roughly 17–113 ms per page (120 DPI, release build).

## License

MIT
