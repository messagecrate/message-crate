# Handwriting fixture

`hello.bin` and `hello.svg` are copied unchanged from the `imessage-database` crate.

- Repository: https://github.com/ReagentX/imessage-exporter
- Path: `imessage-database/test_data/handwritten_message/hello.bin` and `hello.svg`
- Tag: `5.0.1` (commit `33c81a90beb151583983fb6ff000fc6f085ec5e8`), the version in `Cargo.lock`; both files are unchanged since `4.2.0`
- Licence: GPL-3.0-or-later

`hello.bin` is the `payload_data` of a handwritten message that says "hello".
It holds no personal content.
`hello.svg` is what `HandwrittenMessage::render_svg` makes from it at that tag.

The files are GPL, like the crate that uses them.
They live in `imessage-reader` and nowhere else (ADR 0014).
A new `imessage-database` version may render the SVG differently.
The test then fails, and `hello.svg` is copied again from the new tag.
