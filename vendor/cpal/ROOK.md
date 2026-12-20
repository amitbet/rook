# cpal 0.15.3, patched for Rook

crates.io's cpal 0.15.3 with two changes (see the workspace
`[patch.crates-io]`):

- `src/host/webaudio/mod.rs`: the WebAudio host finds `AudioContext` as a
  property of the global object, as cpal 0.16 does, rather than with
  `eval`, which a page whose Content-Security-Policy leaves out
  `'unsafe-eval'` refuses (the web client's does): there cpal found no
  output device.
- Warnings the crates.io build hid (a path dependency shows them): an
  unused import in `src/host/coreaudio/macos/mod.rs`, and in the
  WebAudio host web-sys's deprecated `AudioContextOptions::sample_rate`
  (now `set_sample_rate`, so its options needn't be `mut`) and `AudioBufferSourceNode::set_onended`
  (allowed).

Drop this copy when Rook moves to cpal 0.16 or later.
