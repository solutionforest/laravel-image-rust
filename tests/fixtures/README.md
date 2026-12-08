# Test fixtures

- `DisplayP3.icc`, `AdobeRGB1998.icc` — standard ICC colour profiles (from the macOS
  ColorSync profile set) used only to exercise ICC capture, embedding, and description parsing.
- `animated.webp` — a 4-frame animated WebP (32×24, delays 100/200/100/300 ms, looping) generated
  with `github.com/gen2brain/webp` and committed so both the Rust and Go test suites share the
  same fixture.
