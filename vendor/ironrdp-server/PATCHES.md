Fork of `ironrdp-server` 0.15.0.

## TLS config picked per client

`RdpServerSecurity::TlsPerClient` (`RdpServerBuilder::with_tls_config_per_client`) takes a
`TlsConfigSelector` instead of a `TlsAcceptor` and calls it with each viewer's ClientHello
to get the config for that handshake, or an error that refuses the viewer. rustls negotiates
the first key exchange group in the client's order that the server has, so a server that
prefers a post-quantum group over the client's own order needs a second config and a look at
the ClientHello before choosing.

Otherwise the variant behaves as `Tls`, except that UDP multitransport is not offered: that
reuses the acceptor's one config for the sideband transport. Not upstream.

## No reqwest

Upstream hands CredSSP an `ironrdp_tokio::reqwest::ReqwestNetworkClient`, which is what would
reach a KDC. It passes no Kerberos config, so no KDC request is ever made. `warpgate.patch`
passes a `NoNetworkClient` that refuses every request, so no HTTP client is built outside
`warpgate-tls`, and `Cargo.toml` drops the `reqwest` feature of `ironrdp-tokio`. Not upstream.

## A faster RemoteFX tile coder

Every 64x64 tile of every frame goes through `ironrdp_graphics::rfx_encode_component` three
times (Y, Cb, Cr). Two of its four steps dominate: the forward DWT's vertical pass walks the
tile a column at a time, with a bounds check and a branch per sample, and RLGR writes each
code through a `bitvec` range `fill`/`store_be`, several per coefficient.
`src/encoder/rfx_component.rs` replaces both and keeps IronRDP's sub-band reconstruction. The
vertical pass works on whole rows, which the compiler vectorises. The RLGR coder packs bits in
a 64-bit accumulator and writes whole bytes. Both produce IronRDP's values and bytes, and the
tests compare the DWT, the RLGR coder (both modes, including the too-small-buffer error) and
the whole component against IronRDP's on flat, gradient, edge, noise and sparse inputs and the
i16 extremes. Quantization rounds to the nearest step, as `ironrdp-graphics` 0.12 does.

## RemoteFX picture quality

Two things upstream's encoder still gets wrong:

- **Edge tiles are padded with grey.** A tile at the right or bottom of an update is less than
  64x64, and the colour conversion leaves the rest of it zero, mid grey. The wavelet carries the
  step to that grey back into the picture, and quantization keeps it. `rfx::extend_edges`
  repeats the last column and row instead, as FreeRDP does. Updates the size of a line of text
  are almost all edge tiles.
- **A component over 4 KB ends the session.** Each component gets 4096 bytes; one that needs
  more fails its tile, the update, and then the connection. Fine detail at fine quantization can
  need more, so `rfx::encode_tile_into` encodes such a tile again with the most a component can
  take (64 KB, its length being 16 bits on the wire).

The quantization values themselves are the server's choice (`with_remotefx_quant`); Warpgate
sets finer ones than the default, and the `Viewer graphics` report names them. The tests read
the messages back with IronRDP's own decoder (`TileDecoder`) and bound how far the pixels are
from the bitmap, and check that a flat colour decodes as itself at any tile size.

## Pointer shapes a client cannot take

Upstream drops an `RGBAPointer` or `LargePointer` that the client's negotiated pointer
capabilities do not cover, which leaves the client on the shape before it. `pointer_shape`
in `src/encoder/mod.rs` sends either kind as a New Pointer Update if the client takes one that
size, as a Large Pointer Update if the client takes those, and as the default pointer
otherwise, so a target's large cursors (a scaled display, a larger pointer size) are shown
where the client allows and never leave a stale shape where it does not.

## RemoteFX messages at their exact size

Upstream encodes a frame into one buffer, doubling it and encoding every tile again when it was
too small, and zeroes a scratch buffer of three 4096-byte components per tile for every
message. `RfxEncoder::encode` (`src/encoder/rfx.rs`) encodes each tile, in parallel, into a
buffer of exactly its size, then writes the message once into a buffer of exactly the size its
blocks add up to, laid out as upstream lays it out.

## Changed rectangles encoded together

Upstream's `EncoderIter` encodes the changed rectangles of a bitmap update one blocking task at
a time, so an update that changed in several places uses one core at a time. All of them go to
one blocking task (`UpdateEncoder::bitmaps`), RemoteFX and bitmap rectangles in parallel; they
are still sent one command per rectangle, in the diff's order, and the framebuffer is still
updated after the last.

## Display writes and reports

`dispatch_display_update` (`src/server.rs`) queued each fast-path PDU of at most 16 KB on its
own, and each was written and flushed through TLS on its own. It gathers them into writes of up
to 64 KB. Under the tracing target `ironrdp_server::graphics` it reports the graphics each
activation negotiated (info), each update's encode time and size (trace), and a summary every
10 seconds (debug).

## Tests

The pointer, RemoteFX and update tests are in `src/encoder/` and the write test in
`src/server.rs` (`display_write_tests`): `cargo test -p ironrdp-server --lib encoder` (which
includes `rfx_component`) and `cargo test -p ironrdp-server --lib display_write_tests`. The
crate sets `test = false`, so they only run when the library is named.

## Manifest

`Cargo.toml` is the published one plus `warnings = { level = "allow", priority = 1 }` under
`[lints.rust]`, and `ironrdp-tokio` without its `reqwest` feature. The `tests` directory is
omitted. None of this is in `warpgate.patch` (source-only).
