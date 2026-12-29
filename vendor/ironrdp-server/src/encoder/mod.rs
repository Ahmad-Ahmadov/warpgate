use core::fmt;
use core::num::NonZeroU16;

use ironrdp_acceptor::DesktopSize;
use ironrdp_graphics::diff::{Rect, find_different_rects_sub};
use ironrdp_pdu::codecs::rfx::{OperatingMode, Quant};
use ironrdp_pdu::encode_vec;
use ironrdp_pdu::fast_path::UpdateCode;
use ironrdp_pdu::geometry::{ExclusiveRectangle, InclusiveRectangle};
use ironrdp_pdu::pointer::{
    CachedPointerAttribute, ColorPointerAttribute, LargePointerAttribute, Point16, PointerAttribute,
    PointerPositionAttribute,
};
use ironrdp_pdu::rdp::capability_sets::{CmdFlags, EntropyBits, LargePointerSupportFlags};
use ironrdp_pdu::surface_commands::{ExtendedBitmapDataPdu, SurfaceBitsPdu, SurfaceCommand};
use ironrdp_server_session::UpdateFragmenter;
use tracing::{debug, info, warn};

use self::bitmap::BitmapEncoder;
use self::rfx::RfxEncoder;
use super::BitmapUpdate;
use crate::error::{ServerError, ServerErrorExt as _, ServerResult, ServerResultExt as _};
use crate::macros::time_warn;
use crate::{ColorPointer, DisplayUpdate, Framebuffer, LargePointer, RGBAPointer};

mod bitmap;
mod pointer_mask;
#[cfg(feature = "qoiz")]
pub(crate) mod qoiz;
pub(crate) mod rfx;
mod rfx_component;

use ironrdp_graphics::rdp6::BitmapEncodeError;

/// Warpgate: the tracing target of the display path's own reports, the graphics a viewer
/// negotiated and how its updates fare, so they can be enabled apart from the rest of the crate.
pub(crate) const DISPLAY_TARGET: &str = "ironrdp_server::graphics";

#[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
#[derive(Debug)]
pub(crate) struct UpdateEncoderCodecs {
    remotefx: Option<(EntropyBits, u8, RemoteFxCodec, OperatingMode)>,
    /// Quantization values for the RemoteFX encoder. Independent of
    /// `remotefx` (entropy coder + codec id, negotiated from the client's
    /// capabilities) because this is server-chosen, not client-negotiated:
    /// [MS-RDPRFX] 2.2.2.1.5 leaves quantization entirely up to the sender.
    remotefx_quant: Quant,
    #[cfg(feature = "qoi")]
    qoi: Option<u8>,
    #[cfg(feature = "qoiz")]
    qoiz: Option<u8>,
    /// `(codec_id, color_loss_level)` from the negotiated NsCodec capability.
    #[cfg(feature = "nscodec")]
    nscodec: Option<(u8, u8)>,
}

impl UpdateEncoderCodecs {
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn new() -> Self {
        Self {
            remotefx: None,
            remotefx_quant: Quant::default(),
            #[cfg(feature = "qoi")]
            qoi: None,
            #[cfg(feature = "qoiz")]
            qoiz: None,
            #[cfg(feature = "nscodec")]
            nscodec: None,
        }
    }

    /// Selects the RemoteFX codec the client listed, with its entropy coder, codec id and operational mode.
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn set_remotefx_codec(&mut self, remotefx: Option<(EntropyBits, u8, RemoteFxCodec, OperatingMode)>) {
        self.remotefx = remotefx
    }

    /// Set the quantization values the RemoteFX encoder uses once selected.
    /// Has no effect unless `set_remotefx_codec` also selects RemoteFX; kept
    /// separate because quantization is server policy, not part of codec
    /// selection.
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn set_remotefx_quant(&mut self, quant: Quant) {
        self.remotefx_quant = quant
    }

    #[cfg(feature = "qoi")]
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn set_qoi(&mut self, qoi: Option<u8>) {
        self.qoi = qoi
    }

    #[cfg(feature = "qoiz")]
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn set_qoiz(&mut self, qoiz: Option<u8>) {
        self.qoiz = qoiz
    }

    /// Record the negotiated NsCodec codec id and color-loss level so the
    /// encoder selection path can build an `NsCodecHandler` for this session.
    #[cfg(feature = "nscodec")]
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn set_nscodec(&mut self, nscodec: Option<(u8, u8)>) {
        self.nscodec = nscodec
    }
}

impl Default for UpdateEncoderCodecs {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
pub(crate) struct UpdateEncoder {
    desktop_size: DesktopSize,
    framebuffer: Option<Framebuffer>,
    /// Whether the client may show something newer than `framebuffer`, drawn by another path.
    framebuffer_outdated: bool,
    bitmap_updater: Option<BitmapUpdater>,
    /// Negotiated MultifragmentUpdate reassembly buffer size. Used to split
    /// oversized bitmaps into strips that fit within the limit when sent as
    /// uncompressed surface commands.
    max_request_size: usize,
    /// Client's advertised New Pointer Update cache size (MS-RDPBCGR 2.2.7.1.5
    /// `pointerCacheSize`). Zero means the client did not advertise support for the
    /// New Pointer Update; a pointer shape then goes as the default pointer and
    /// `CachedPointer` is skipped, rather than sending a PDU the client did not agree to
    /// accept. It is also the number of cache entries a New, Large or Cached Pointer Update
    /// can use.
    pointer_cache_size: u16,
    /// Client's advertised Color Pointer Update cache size (MS-RDPBCGR 2.2.7.1.5
    /// `colorPointerCacheSize`): the number of cache entries a Color Pointer Update can use.
    color_pointer_cache_size: u16,
    /// Client's advertised Large Pointer Capability Set flags (MS-RDPBCGR 2.2.7.2.7).
    /// Empty when the client didn't send this capability set at all. Governs both the
    /// pointer size ceiling for `RGBAPointer` (32x32 with no flags, 96x96 with
    /// `UP_TO_96X96_PIXELS`) and whether the dedicated `LargePointer` update, up to
    /// 384x384, is usable at all (`UP_TO_384X384_PIXELS`).
    large_pointer_flags: LargePointerSupportFlags,
}

impl fmt::Debug for UpdateEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateEncoder")
            .field("bitmap_update", &self.bitmap_updater)
            .finish()
    }
}

impl UpdateEncoder {
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn new(
        desktop_size: DesktopSize,
        surface_flags: CmdFlags,
        codecs: UpdateEncoderCodecs,
        max_request_size: u32,
        pointer_cache_size: u16,
        color_pointer_cache_size: u16,
        large_pointer_flags: LargePointerSupportFlags,
    ) -> ServerResult<Self> {
        let (bitmap_updater, graphics) = if surface_flags.contains(CmdFlags::SET_SURFACE_BITS) {
            match codecs {
                #[cfg(feature = "qoiz")]
                UpdateEncoderCodecs { qoiz: Some(id), .. } => {
                    (BitmapUpdater::Qoiz(QoizHandler::new(id)?), "QOIZ".to_owned())
                }
                #[cfg(feature = "qoi")]
                UpdateEncoderCodecs { qoi: Some(id), .. } => (BitmapUpdater::Qoi(QoiHandler::new(id)), "QOI".to_owned()),
                UpdateEncoderCodecs {
                    remotefx: Some((algo, id, codec, mode)),
                    remotefx_quant,
                    ..
                } => {
                    let command = codec.surface_bits_command(surface_flags);
                    let graphics = format!(
                        "{codec:?} ({algo:?}) in {command:?} Surface Bits, quantization {}",
                        quant_values(&remotefx_quant)
                    );
                    let handler = RemoteFxHandler::new(algo, remotefx_quant, id, desktop_size, mode, command);
                    (BitmapUpdater::RemoteFx(handler), graphics)
                }
                // NSCodec is the lowest-priority codec because it predates
                // RemoteFX and produces larger output. It's relevant mainly
                // for clients (notably macOS Microsoft Remote Desktop /
                // Windows App) whose legacy bitmap-codec list advertises
                // only NSCodec — those clients would otherwise fall through
                // to raw/RLE BitmapUpdate at much higher bandwidth.
                #[cfg(feature = "nscodec")]
                UpdateEncoderCodecs {
                    nscodec: Some((id, cll)),
                    ..
                } => (BitmapUpdater::NsCodec(NsCodecHandler::new(id, cll)), "NSCodec".to_owned()),
                // No shared codec: send RDP 6.0 compressed bitmap updates,
                // which every client decodes and which are lossless, rather
                // than uncompressed surface bits (~25x the bytes on a moving
                // 1080p window).
                _ => (
                    BitmapUpdater::Bitmap(BitmapHandler::new()),
                    "RDP 6.0 bitmaps (lossless, no codec in common)".to_owned(),
                ),
            }
        } else {
            (
                BitmapUpdater::Bitmap(BitmapHandler::new()),
                "RDP 6.0 bitmaps (lossless, no surface commands)".to_owned(),
            )
        };
        info!(
            target: DISPLAY_TARGET,
            %graphics,
            width = desktop_size.width,
            height = desktop_size.height,
            pointer_cache_size,
            large_pointers = ?large_pointer_flags,
            "Viewer graphics"
        );

        Ok(Self {
            desktop_size,
            framebuffer: None,
            framebuffer_outdated: false,
            bitmap_updater: Some(bitmap_updater),
            max_request_size: usize::try_from(max_request_size)
                .map_err(|e| ServerError::custom("max_request_size", e))?,
            pointer_cache_size,
            color_pointer_cache_size,
            large_pointer_flags,
        })
    }

    /// Whether a `width`x`height` pointer shape fits the Color/New Pointer Update
    /// ceiling: 96x96 if the client's Large Pointer Capability Set includes
    /// `UP_TO_96X96_PIXELS` (MS-RDPBCGR 2.2.9.1.1.4.4's width/height field docs; New
    /// Pointer Update carries the same `ColorPointerAttribute` internally, so the same
    /// ceiling applies to both), 32x32 otherwise. Shapes above this ceiling need the
    /// dedicated Large Pointer Update instead (see `large_pointer_update_supported`).
    fn color_or_new_pointer_size_ok(&self, width: u16, height: u16) -> bool {
        let max = self.color_or_new_pointer_ceiling();
        width <= max && height <= max
    }

    fn color_or_new_pointer_ceiling(&self) -> u16 {
        if self
            .large_pointer_flags
            .contains(LargePointerSupportFlags::UP_TO_96X96_PIXELS)
        {
            96
        } else {
            32
        }
    }

    /// The largest pointer width and height this encoder sends as a [`ColorPointer`]: 384 when the client takes the
    /// Fast-Path Large Pointer Update (`LARGE_POINTER_FLAG_384x384` and a nonzero `pointerCacheSize`), otherwise the
    /// Color/New Pointer Update ceiling, 96 with `LARGE_POINTER_FLAG_96x96` and 32 without. An [`RGBAPointer`] gets
    /// the same limit while `pointerCacheSize` is nonzero, and is dropped at any size while it is 0.
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn max_pointer_size(&self) -> u16 {
        if self.pointer_cache_size != 0 && self.large_pointer_update_supported() {
            384
        } else {
            self.color_or_new_pointer_ceiling()
        }
    }

    /// Whether `cache_index` is a cache entry the client has (MS-RDPBCGR 2.2.9.1.1.4.4: the number
    /// of cache entries is given by the Pointer Capability Set). mstsc ends the session when a
    /// pointer update names an entry past its cache, and FreeRDP drops the connection.
    fn cache_index_ok(update: &str, cache_index: u16, cache_size: u16) -> bool {
        if cache_index < cache_size {
            return true;
        }
        warn!(
            cache_index,
            cache_size, "Dropping {update} update: cache index is not in the client's pointer cache"
        );
        false
    }

    /// Whether the client negotiated the dedicated Fast-Path Large Pointer Update
    /// itself. Per MS-RDPBCGR 2.2.7.2.7, only `UP_TO_384X384_PIXELS` unlocks this PDU;
    /// `UP_TO_96X96_PIXELS` alone only raises the Color/New Pointer Update ceiling and
    /// does not enable it.
    fn large_pointer_update_supported(&self) -> bool {
        self.large_pointer_flags
            .contains(LargePointerSupportFlags::UP_TO_384X384_PIXELS)
    }

    /// Whether a `width`x`height` pointer shape fits the negotiated pointer size ceiling,
    /// and whether it must be promoted to a Fast-Path Large Pointer Update (`Some(true)`),
    /// sent as a regular Color/New Pointer Update (`Some(false)`), or dropped (`None`).
    ///
    /// Uses [2.2.7.1.5] Pointer Capability Set (`pointerCacheSize`), [2.2.7.2.7] Large Pointer
    /// Capability Set (`largePointerSupportFlags`), [2.2.9.1.1.4.4] Color Pointer Update, and
    /// [2.2.9.1.2.1.11] Fast-Path Large Pointer Update.
    ///
    /// [2.2.7.1.5]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/92fd4b15-c3c1-4435-8f5b-fb0101e0f105
    /// [2.2.7.2.7]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/4ef45f93-42a2-4989-9308-9e1fd5eedd3e
    /// [2.2.9.1.1.4.4]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/09cb545c-6947-4090-a7bd-9a9ab4c2a225
    /// [2.2.9.1.2.1.11]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/f2bfd2bc-cb5f-416a-8c80-acbf14a6f4fd
    fn pointer_needs_large_update(&self, width: u16, height: u16) -> Option<bool> {
        let max = self.max_pointer_size();
        if self.color_or_new_pointer_size_ok(width, height) {
            Some(false)
        } else if width <= max && height <= max {
            // Above the Color/New Pointer Update ceiling, `max` is 384 only when the Large Pointer Update is usable.
            Some(true)
        } else {
            None
        }
    }

    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn update(&mut self, update: DisplayUpdate) -> EncoderIter<'_> {
        EncoderIter {
            encoder: self,
            state: State::Start(update),
        }
    }

    /// Encodes `area` again from the desktop this encoder keeps, as the client was last sent it.
    ///
    /// The encoder keeps the desktop from the latest bitmap update that covers all of it, with every later update
    /// applied.
    /// Before such an update it holds no pixels, and the iterator yields nothing.
    /// It also yields nothing from [`Self::mark_framebuffer_outdated`] until another such update.
    pub(crate) fn redraw(&mut self, area: &InclusiveRectangle) -> EncoderIter<'_> {
        let state = match self
            .framebuffer
            .as_ref()
            .filter(|_| !self.framebuffer_outdated)
            .and_then(|framebuffer| framebuffer.copy_area(area))
        {
            // The area comes from the kept desktop, so comparing it with that would leave nothing to send.
            Some(bitmap) => State::BitmapDiffs {
                diffs: self.split_diff(Rect {
                    x: 0,
                    y: 0,
                    width: bitmap.width.get().into(),
                    height: bitmap.height.get().into(),
                }),
                bitmap,
            },
            None => State::Ended,
        };
        EncoderIter { encoder: self, state }
    }

    /// Records that the client may show something newer than the desktop this encoder keeps.
    ///
    /// Updates are still compared with that desktop.
    pub(crate) fn mark_framebuffer_outdated(&mut self) {
        self.framebuffer_outdated = true;
    }

    /// Whether [`Self::redraw`] has a desktop to encode from.
    pub(crate) fn can_redraw(&self) -> bool {
        self.framebuffer.is_some() && !self.framebuffer_outdated
    }

    /// Drops the desktop this encoder keeps.
    ///
    /// Until an update covers the whole desktop again, updates are sent as they are instead of compared with it.
    pub(crate) fn discard_framebuffer(&mut self) {
        self.framebuffer = None;
    }

    /// Sends bitmap updates without their Compressed Data Header, for a client whose General Capability Set has
    /// `NO_BITMAP_COMPRESSION_HDR` (MS-RDPBCGR 2.2.7.1.1).
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) fn omit_bitmap_compression_header(&mut self) {
        if let Some(BitmapUpdater::Bitmap(handler)) = self.bitmap_updater.as_mut() {
            handler.bitmap.omit_compression_header();
        }
    }

    /// Sets the desktop size of the next updates.
    ///
    /// In RemoteFX video mode, the next frame carries the encode headers again with the new channel size, which
    /// [2.2.2.2.4] TS_RFX_CONTEXT allows anywhere in a video-mode stream.
    ///
    /// [2.2.2.2.4]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdprfx/bde1ce78-5d9e-44c1-8a15-5843fa12270a
    ///
    /// # Panics
    ///
    /// Panics if an earlier bitmap encode was dropped before it completed, which leaves the
    /// encoder without its bitmap updater.
    #[cfg_attr(feature = "__test", visibility::make(pub))]
    pub(crate) fn set_desktop_size(&mut self, size: DesktopSize) {
        self.desktop_size = size;
        self.bitmap_updater
            .as_mut()
            .expect("bitmap updater always Some")
            .set_desktop_size(size);
    }

    /// Warpgate: the update for a 32 bpp pointer shape, whether it came as an `RGBAPointer` or
    /// a `LargePointer`: a New Pointer Update if the client takes one that size, otherwise a
    /// Large Pointer Update if the client takes those, otherwise the client's default pointer.
    /// Upstream drops a shape the client cannot take, which leaves the client showing the
    /// shape before it, one the application has already moved away from. `None` only for a
    /// cache entry the client does not have.
    fn pointer_shape(&self, ptr: RGBAPointer) -> Option<ServerResult<UpdateFragmenter>> {
        if self.pointer_cache_size == 0 {
            debug!("Client did not advertise New Pointer Update support, sending the default pointer");
            return Some(Self::default_pointer());
        }
        let Some(large) = self.pointer_needs_large_update(ptr.width, ptr.height) else {
            debug!(
                "{}x{} pointer is larger than the client negotiated, sending the default pointer",
                ptr.width, ptr.height,
            );
            return Some(Self::default_pointer());
        };
        if !Self::cache_index_ok("pointer", ptr.cache_index, self.pointer_cache_size) {
            return None;
        }
        Some(if large {
            Self::large_pointer(LargePointer {
                cache_index: ptr.cache_index,
                width: ptr.width,
                height: ptr.height,
                hot_x: ptr.hot_x,
                hot_y: ptr.hot_y,
                data: ptr.data,
            })
        } else {
            Self::rgba_pointer(ptr)
        })
    }

    fn rgba_pointer(ptr: RGBAPointer) -> ServerResult<UpdateFragmenter> {
        let xor_mask = ptr.data;
        let and_mask = pointer_mask::and_mask_from_alpha(&xor_mask, ptr.width, ptr.height);

        let hot_spot = Point16 {
            x: ptr.hot_x,
            y: ptr.hot_y,
        };
        let color_pointer = ColorPointerAttribute {
            cache_index: ptr.cache_index,
            hot_spot,
            width: ptr.width,
            height: ptr.height,
            xor_mask: &xor_mask,
            and_mask: &and_mask,
        };
        let ptr = PointerAttribute {
            xor_bpp: 32,
            color_pointer,
        };
        Ok(UpdateFragmenter::new(
            UpdateCode::NewPointer,
            encode_vec(&ptr).map_err(ServerError::encode)?,
        ))
    }

    fn large_pointer(ptr: LargePointer) -> ServerResult<UpdateFragmenter> {
        let xor_mask = ptr.data;
        let and_mask = pointer_mask::and_mask_from_alpha(&xor_mask, ptr.width, ptr.height);

        let hot_spot = Point16 {
            x: ptr.hot_x,
            y: ptr.hot_y,
        };
        let large_pointer = LargePointerAttribute {
            xor_bpp: 32,
            cache_index: ptr.cache_index,
            hot_spot,
            width: ptr.width,
            height: ptr.height,
            xor_mask: &xor_mask,
            and_mask: &and_mask,
        };
        Ok(UpdateFragmenter::new(
            UpdateCode::LargePointer,
            encode_vec(&large_pointer).map_err(ServerError::encode)?,
        ))
    }

    fn color_pointer(ptr: ColorPointer, large: bool) -> ServerResult<UpdateFragmenter> {
        let hot_spot = Point16 {
            x: ptr.hot_x,
            y: ptr.hot_y,
        };
        let (code, data) = if large {
            // MS-RDPBCGR 2.2.9.1.1.4.4 defines TS_COLORPOINTERATTRIBUTE's xorMaskData
            // as 24 bpp, and MS-RDPBCGR 2.2.9.1.2.1.11 carries that bit depth in
            // TS_FP_LARGEPOINTERATTRIBUTE::xorBpp.
            let ptr = LargePointerAttribute {
                xor_bpp: 24,
                cache_index: ptr.cache_index,
                hot_spot,
                width: ptr.width,
                height: ptr.height,
                xor_mask: &ptr.xor_mask,
                and_mask: &ptr.and_mask,
            };
            (UpdateCode::LargePointer, encode_vec(&ptr).map_err(ServerError::encode)?)
        } else {
            let ptr = ColorPointerAttribute {
                cache_index: ptr.cache_index,
                hot_spot,
                width: ptr.width,
                height: ptr.height,
                xor_mask: &ptr.xor_mask,
                and_mask: &ptr.and_mask,
            };
            (UpdateCode::ColorPointer, encode_vec(&ptr).map_err(ServerError::encode)?)
        };
        Ok(UpdateFragmenter::new(code, data))
    }

    fn cached_pointer(cache_index: u16) -> ServerResult<UpdateFragmenter> {
        let ptr = CachedPointerAttribute { cache_index };
        Ok(UpdateFragmenter::new(
            UpdateCode::CachedPointer,
            encode_vec(&ptr).map_err(ServerError::encode)?,
        ))
    }

    fn default_pointer() -> ServerResult<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(UpdateCode::DefaultPointer, vec![]))
    }

    fn hide_pointer() -> ServerResult<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(UpdateCode::HiddenPointer, vec![]))
    }

    fn pointer_position(pos: PointerPositionAttribute) -> ServerResult<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(
            UpdateCode::PositionPointer,
            encode_vec(&pos).map_err(ServerError::encode)?,
        ))
    }

    fn bitmap_diffs(&mut self, bitmap: &BitmapUpdate) -> Vec<Rect> {
        // TODO: we may want to make it optional for servers that already provide damaged regions
        const USE_DIFFS: bool = true;

        let diffs = if let Some(Framebuffer {
            data,
            stride,
            width,
            height,
            ..
        }) = USE_DIFFS.then_some(self.framebuffer.as_ref()).flatten()
        {
            find_different_rects_sub::<4>(
                data,
                *stride,
                width.get().into(),
                height.get().into(),
                &bitmap.data,
                bitmap.stride.get(),
                bitmap.width.get().into(),
                bitmap.height.get().into(),
                bitmap.x.into(),
                bitmap.y.into(),
            )
        } else {
            vec![Rect {
                x: 0,
                y: 0,
                width: bitmap.width.get().into(),
                height: bitmap.height.get().into(),
            }]
        };

        // Subdivide diff rects whose uncompressed size would exceed the
        // MultifragmentUpdate reassembly buffer.
        let mut tiled = Vec::with_capacity(diffs.len());
        for rect in diffs {
            if self.tile_bytes(rect.width, rect.height) <= self.max_tile_bytes() {
                tiled.push(rect);
            } else {
                let rects = self.split_diff(rect);
                tiled.extend(rects);
            }
        }
        tiled
    }

    /// Uncompressed size a tile may have so that its encoded update fits `max_request_size`.
    ///
    /// A tile is sized before it is encoded and cannot be re-encoded smaller afterwards
    /// (RemoteFX and QOIZ keep state across updates), so room is held back for what encoding
    /// adds: the update and bitmap headers (tens of bytes; raw and QOI output is otherwise
    /// no larger than the pixels, and the other codecs compress).
    fn max_tile_bytes(&self) -> usize {
        self.max_request_size - self.max_request_size / 64
    }

    /// The grid, in pixels, a tile's encoding covers. RemoteFX encodes whole 64x64 tiles
    /// ([2.2.2.3.4.1] TS_RFX_TILE), padding the ones at a rect's right and bottom edges, so a
    /// one-row strip costs as much as 64 rows. Other tiles keep widths in multiples of 4, which
    /// the legacy bitmap encoder requires.
    ///
    /// [2.2.2.3.4.1]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdprfx/89e669ed-b6dd-4591-a267-73a72bc6d84e
    fn tile_grid(&self) -> (usize, usize) {
        match self.bitmap_updater {
            Some(BitmapUpdater::RemoteFx(_)) => (64, 64),
            _ => (4, 1),
        }
    }

    /// Uncompressed size of a tile once its encoding is padded to [`Self::tile_grid`].
    fn tile_bytes(&self, width: usize, height: usize) -> usize {
        let (grid_width, grid_height) = self.tile_grid();
        width.next_multiple_of(grid_width) * height.next_multiple_of(grid_height) * 4
    }

    /// Split a rect into tiles that fit within `max_tile_bytes`, on the codec's tile grid.
    /// Splits by height first, then by width within each horizontal strip.
    fn split_diff(&self, rect: Rect) -> Vec<Rect> {
        let mut rects = Vec::new();
        let (grid_width, grid_height) = self.tile_grid();

        let max_height = (self.max_tile_bytes() / self.tile_bytes(rect.width, grid_height)).max(1) * grid_height;
        let mut y = rect.y;
        let y_end = rect.y + rect.height;
        while y < y_end {
            let h = (y_end - y).min(max_height);
            // Width splitting is unlikely in practice (would require
            // max_request_size < ~256 KB), but ensures correctness.
            let max_width = (self.max_tile_bytes() / self.tile_bytes(grid_width, h)).max(1) * grid_width;
            let mut x = rect.x;
            let x_end = rect.x + rect.width;
            while x < x_end {
                let w = (x_end - x).min(max_width);
                rects.push(Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                });
                x += max_width;
            }
            y += max_height;
        }

        rects
    }

    fn bitmap_update_framebuffer(&mut self, bitmap: BitmapUpdate, diffs: &[Rect]) {
        if bitmap.x == 0
            && bitmap.y == 0
            && bitmap.width.get() == self.desktop_size.width
            && bitmap.height.get() == self.desktop_size.height
        {
            match bitmap.try_into() {
                Ok(framebuffer) => {
                    self.framebuffer = Some(framebuffer);
                    self.framebuffer_outdated = false;
                }
                Err(err) => warn!("Failed to convert bitmap to framebuffer: {}", err),
            }
        } else if let Some(fb) = self.framebuffer.as_mut() {
            fb.update_diffs(&bitmap, diffs);
        }
    }

    /// Warpgate: encode every changed rectangle of one bitmap update in a single blocking task,
    /// side by side where the codec allows it. Upstream handed the blocking pool one rectangle at
    /// a time, and sent each before encoding the next, so an update that changed in several
    /// places kept one core busy at a time.
    async fn bitmaps(&mut self, bitmaps: Vec<BitmapUpdate>) -> ServerResult<Vec<UpdateFragmenter>> {
        // Move the bitmap updater to satisfy spawn_blocking 'static requirement.
        // It is restored after the blocking operation completes.
        let mut updater = self.bitmap_updater.take().expect("bitmap updater always Some");

        let (result, updater) = tokio::task::spawn_blocking(move || {
            let result = time_warn!("Encoding bitmap", 10, updater.handle_all(&bitmaps));
            (result, updater)
        })
        .await
        .map_err(|e| ServerError::custom("bitmap encoder task", e))?;

        self.bitmap_updater = Some(updater);

        result
    }
}

/// The parts of `bitmap` the changed rectangles `diffs` cover, as bitmaps of their own, or `None`
/// if one of them is not inside it.
fn sub_bitmaps(bitmap: &BitmapUpdate, diffs: &[Rect]) -> ServerResult<Option<Vec<BitmapUpdate>>> {
    let invalid = |reason: &'static str| ServerError::reason("bitmap diff", reason);
    let mut subs = Vec::with_capacity(diffs.len());
    for rect in diffs {
        let Rect { x, y, width, height } = *rect;
        let x = u16::try_from(x).map_err(|_| invalid("invalid `x`: out of range integral conversion"))?;
        let y = u16::try_from(y).map_err(|_| invalid("invalid `y`: out of range integral conversion"))?;
        let width = u16::try_from(width).map_err(|_| invalid("invalid `width`: out of range integral conversion"))?;
        let width = NonZeroU16::new(width).ok_or_else(|| invalid("rectangle width cannot be zero"))?;
        let height =
            u16::try_from(height).map_err(|_| invalid("invalid `height`: out of range integral conversion"))?;
        let height = NonZeroU16::new(height).ok_or_else(|| invalid("rectangle height cannot be zero"))?;
        let Some(sub) = bitmap.sub(x, y, width, height) else {
            return Ok(None);
        };
        subs.push(sub);
    }
    Ok(Some(subs))
}

/// Warpgate: RemoteFX quantization values in the order TS_RFX_CODEC_QUANT carries them, LL3
/// first and HH1 last, for the report of the graphics a viewer negotiated.
fn quant_values(quant: &Quant) -> String {
    [
        quant.ll3, quant.lh3, quant.hl3, quant.hh3, quant.lh2, quant.hl2, quant.hh2, quant.lh1, quant.hl1, quant.hh1,
    ]
    .map(|value| value.to_string())
    .join(",")
}

#[derive(Default)]
enum State {
    Start(DisplayUpdate),
    /// The changed rectangles of `bitmap`, still to be encoded.
    BitmapDiffs {
        diffs: Vec<Rect>,
        bitmap: BitmapUpdate,
    },
    /// Warpgate: every changed rectangle of `bitmap` encoded, the updates for them left to hand
    /// out; `diffs` goes into the framebuffer once they have all been.
    BitmapEncoded {
        updates: std::vec::IntoIter<UpdateFragmenter>,
        bitmap: BitmapUpdate,
        diffs: Vec<Rect>,
    },
    #[default]
    Ended,
}

#[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
pub(crate) struct EncoderIter<'a> {
    encoder: &'a mut UpdateEncoder,
    state: State,
}

impl EncoderIter<'_> {
    #[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
    pub(crate) async fn next(&mut self) -> Option<ServerResult<UpdateFragmenter>> {
        loop {
            let state = core::mem::take(&mut self.state);
            let pointer = matches!(
                state,
                State::Start(
                    DisplayUpdate::PointerPosition(_)
                        | DisplayUpdate::RGBAPointer(_)
                        | DisplayUpdate::LargePointer(_)
                        | DisplayUpdate::ColorPointer(_)
                        | DisplayUpdate::HidePointer
                        | DisplayUpdate::DefaultPointer
                        | DisplayUpdate::CachedPointer(_)
                )
            );
            let encoder = &mut self.encoder;

            let res = match state {
                State::Start(update) => match update {
                    DisplayUpdate::Bitmap(bitmap) => {
                        let ds = encoder.desktop_size;
                        if bitmap.x + bitmap.width.get() > ds.width || bitmap.y + bitmap.height.get() > ds.height {
                            debug!(
                                "Dropping bitmap update that exceeds desktop size: \
                                 bitmap ({}, {}) {}x{} vs desktop {}x{}",
                                bitmap.x, bitmap.y, bitmap.width, bitmap.height, ds.width, ds.height,
                            );
                            continue;
                        }
                        let diffs = encoder.bitmap_diffs(&bitmap);
                        self.state = State::BitmapDiffs { diffs, bitmap };
                        continue;
                    }
                    DisplayUpdate::PointerPosition(pos) => UpdateEncoder::pointer_position(pos),
                    DisplayUpdate::RGBAPointer(ptr) => {
                        let Some(update) = encoder.pointer_shape(ptr) else {
                            continue;
                        };
                        update
                    }
                    DisplayUpdate::LargePointer(LargePointer {
                        cache_index,
                        width,
                        height,
                        hot_x,
                        hot_y,
                        data,
                    }) => {
                        let shape = RGBAPointer {
                            cache_index,
                            width,
                            height,
                            hot_x,
                            hot_y,
                            data,
                        };
                        let Some(update) = encoder.pointer_shape(shape) else {
                            continue;
                        };
                        update
                    }
                    DisplayUpdate::ColorPointer(ptr) => {
                        let Some(large) = encoder.pointer_needs_large_update(ptr.width, ptr.height) else {
                            debug!(
                                width = ptr.width,
                                height = ptr.height,
                                "Dropping ColorPointer update exceeding the negotiated pointer size"
                            );
                            continue;
                        };
                        let cache_size = if large {
                            encoder.pointer_cache_size
                        } else {
                            encoder.color_pointer_cache_size
                        };
                        if !UpdateEncoder::cache_index_ok("ColorPointer", ptr.cache_index, cache_size) {
                            continue;
                        }
                        UpdateEncoder::color_pointer(ptr, large)
                    }
                    DisplayUpdate::HidePointer => UpdateEncoder::hide_pointer(),
                    DisplayUpdate::DefaultPointer => UpdateEncoder::default_pointer(),
                    DisplayUpdate::CachedPointer(idx) => {
                        if encoder.pointer_cache_size == 0 {
                            debug!(
                                "Dropping CachedPointer update: client did not advertise New Pointer Update support"
                            );
                            continue;
                        }
                        // The entry was filled by a Color or a New Pointer Update.
                        let cache_size = encoder.pointer_cache_size.max(encoder.color_pointer_cache_size);
                        if !UpdateEncoder::cache_index_ok("CachedPointer", idx, cache_size) {
                            continue;
                        }
                        UpdateEncoder::cached_pointer(idx)
                    }
                    DisplayUpdate::Resize(_) | DisplayUpdate::GraphicsResize(_) => return None,
                },
                State::BitmapDiffs { diffs, bitmap } => {
                    let subs = match sub_bitmaps(&bitmap, &diffs) {
                        Ok(Some(subs)) => subs,
                        Ok(None) => {
                            warn!("Failed to extract bitmap subregion");
                            return None;
                        }
                        Err(error) => return Some(Err(error)),
                    };
                    let updates = if subs.is_empty() {
                        Vec::new()
                    } else {
                        match encoder.bitmaps(subs).await {
                            Ok(updates) => updates,
                            Err(error) => return Some(Err(error)),
                        }
                    };
                    self.state = State::BitmapEncoded {
                        updates: updates.into_iter(),
                        bitmap,
                        diffs,
                    };
                    continue;
                }
                State::BitmapEncoded {
                    mut updates,
                    bitmap,
                    diffs,
                } => {
                    let Some(update) = updates.next() else {
                        encoder.bitmap_update_framebuffer(bitmap, &diffs);
                        self.state = State::Ended;
                        return None;
                    };
                    self.state = State::BitmapEncoded { updates, bitmap, diffs };
                    Ok(update)
                }
                State::Ended => return None,
            };

            // The tiling allowance is an estimate, not a bound for every codec or
            // pointer shape. Never send a fragmented update that could overflow the
            // client's negotiated reassembly buffer, even if encoding expands it.
            let update = match res {
                Ok(update) if encoder.max_request_size < update.data_len() => update,
                res => return Some(res),
            };
            // A pointer update is dropped, like one over the negotiated pointer size: the
            // client keeps its current pointer. Leaving out part of a bitmap would leave the
            // client's screen wrong, so that ends the update stream instead.
            if pointer {
                debug!(
                    len = update.data_len(),
                    max_request_size = encoder.max_request_size,
                    "Dropping pointer update: encoded update exceeds negotiated maximum"
                );
                continue;
            }
            return Some(Err(ServerError::reason(
                "fast-path update",
                format!(
                    "encoded update of {} bytes exceeds negotiated maximum of {} bytes",
                    update.data_len(),
                    encoder.max_request_size
                ),
            )));
        }
    }
}

#[derive(Debug)]
enum BitmapUpdater {
    Bitmap(BitmapHandler),
    RemoteFx(RemoteFxHandler),
    #[cfg(feature = "qoi")]
    Qoi(QoiHandler),
    #[cfg(feature = "qoiz")]
    Qoiz(QoizHandler),
    #[cfg(feature = "nscodec")]
    NsCodec(NsCodecHandler),
}

impl BitmapUpdater {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        match self {
            Self::Bitmap(up) => up.handle(bitmap),
            Self::RemoteFx(up) => up.handle(bitmap),
            #[cfg(feature = "qoi")]
            Self::Qoi(up) => up.handle(bitmap),
            #[cfg(feature = "qoiz")]
            Self::Qoiz(up) => up.handle(bitmap),
            #[cfg(feature = "nscodec")]
            Self::NsCodec(up) => up.handle(bitmap),
        }
    }

    /// Warpgate: the update for each of `bitmaps`, in order. RemoteFX encodes a rectangle from
    /// its pixels alone, so its rectangles are encoded side by side; the others keep a buffer
    /// or a stream from one rectangle to the next and go one at a time.
    fn handle_all(&mut self, bitmaps: &[BitmapUpdate]) -> ServerResult<Vec<UpdateFragmenter>> {
        match self {
            Self::RemoteFx(up) => up.encode_all(bitmaps),
            other => bitmaps.iter().map(|bitmap| other.handle(bitmap)).collect(),
        }
    }

    fn set_desktop_size(&mut self, size: DesktopSize) {
        if let Self::RemoteFx(up) = self {
            up.set_desktop_size(size)
        }
    }
}

/// `encode` applied to each of `bitmaps` and its position, in parallel when the `rayon` feature
/// is on, the results in the order of `bitmaps`.
fn encode_each<F>(bitmaps: &[BitmapUpdate], encode: F) -> ServerResult<Vec<UpdateFragmenter>>
where
    F: Fn(usize, &BitmapUpdate) -> ServerResult<UpdateFragmenter> + Sync + Send,
{
    #[cfg(feature = "rayon")]
    use rayon::prelude::*;

    #[cfg(feature = "rayon")]
    let bitmaps = bitmaps.par_iter();
    #[cfg(not(feature = "rayon"))]
    let bitmaps = bitmaps.iter();

    bitmaps
        .enumerate()
        .map(|(position, bitmap)| encode(position, bitmap))
        .collect()
}

trait BitmapUpdateHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter>;
}

struct BitmapHandler {
    bitmap: BitmapEncoder,
    buffer: Vec<u8>,
}

impl fmt::Debug for BitmapHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BitmapHandler").finish()
    }
}

impl BitmapHandler {
    fn new() -> Self {
        Self {
            bitmap: BitmapEncoder::new(),
            buffer: Vec::new(),
        }
    }
}

impl BitmapUpdateHandler for BitmapHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        let min_len = bitmap.data.len() * 2; // TODO: estimate bitmap encoded size
        if self.buffer.len() < min_len {
            self.buffer.resize(min_len, 0);
        }
        let len = loop {
            match self.bitmap.encode(bitmap, self.buffer.as_mut_slice()) {
                Err(err) => match err {
                    BitmapEncodeError::Encode(e) => match e.kind() {
                        ironrdp_core::EncodeErrorKind::NotEnoughBytes { .. } => {
                            self.buffer.resize(self.buffer.len() * 2, 0);
                            debug!(len = self.buffer.len(), "Resized bitmap encoder buffer");
                        }
                        _ => return Err(ServerError::encode(e)).with_context("bitmap encode error"),
                    },
                    BitmapEncodeError::Rle(e) => return Err(ServerError::custom("bitmap RLE encode error", e)),
                },
                Ok(len) => break len,
            }
        };

        // INVARIANT: The encoder writes every byte up to `len`, so what an earlier, larger update left past it is never
        // sent.
        Ok(UpdateFragmenter::new(UpdateCode::Bitmap, self.buffer[..len].to_vec()))
    }
}

/// A RemoteFX codec GUID from the client's [2.2.7.2.10.1.1] Bitmap Codec (TS_BITMAPCODEC) list.
///
/// [2.2.7.2.10.1.1]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/86507fed-a0ee-4242-b802-237534a8f65e
#[cfg_attr(any(feature = "__test", feature = "__bench"), visibility::make(pub))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteFxCodec {
    /// `CODEC_GUID_REMOTEFX`
    RemoteFx,
    /// `CODEC_GUID_IMAGE_REMOTEFX`
    ImageRemoteFx,
}

impl RemoteFxCodec {
    /// The surface command that carries this codec's data.
    ///
    /// [3.1.8.3.1] Encode Message Sequencing puts a RemoteFX stream in a Stream Surface Bits
    /// command; it is sent when the client sets `STREAM_SURFACE_BITS` in its [2.2.7.2.9]
    /// Surface Commands Capability Set (TS_SURFCMDS_CAPABILITYSET). Windows 10 mstsc shows a
    /// black session when RemoteFX data comes in a Set Surface Bits command, and reports an
    /// internal error when ImageRemoteFX data comes in a Stream Surface Bits command, so
    /// ImageRemoteFX keeps Set Surface Bits. A client that does not set `STREAM_SURFACE_BITS`
    /// also keeps getting RemoteFX data in Set Surface Bits, as before this command choice.
    ///
    /// [3.1.8.3.1]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdprfx/028ed301-385c-4b17-84ec-0a158a22c1b2
    /// [2.2.7.2.9]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/aa953018-c0a8-4761-bb12-86586c2cd56a
    fn surface_bits_command(self, surface_flags: CmdFlags) -> SurfaceBitsCommand {
        match self {
            Self::RemoteFx if surface_flags.contains(CmdFlags::STREAM_SURFACE_BITS) => SurfaceBitsCommand::Stream,
            Self::RemoteFx | Self::ImageRemoteFx => SurfaceBitsCommand::Set,
        }
    }
}

/// The command that carries bitmap data, one of the [2.2.9.2] Surface Commands.
///
/// [2.2.9.2]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/397d6c54-a897-498d-933b-300fed41ec8c
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceBitsCommand {
    /// [2.2.9.2.1] Set Surface Bits Command (TS_SURFCMD_SET_SURF_BITS)
    ///
    /// [2.2.9.2.1]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/776dbdaf-7619-45fd-9a90-ebfd07802b24
    Set,
    /// [2.2.9.2.2] Stream Surface Bits Command (TS_SURFCMD_STREAM_SURF_BITS)
    ///
    /// [2.2.9.2.2]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/b2218638-3cf9-4f2f-be61-b096ec3c8dc5
    Stream,
}

#[derive(Debug, Clone)]
struct RemoteFxHandler {
    remotefx: RfxEncoder,
    codec_id: u8,
    desktop_size: DesktopSize,
    /// Whether the next frame starts a stream, which the encode headers begin.
    headers_due: bool,
    command: SurfaceBitsCommand,
}

impl RemoteFxHandler {
    fn new(
        algo: EntropyBits,
        quant: Quant,
        codec_id: u8,
        desktop_size: DesktopSize,
        mode: OperatingMode,
        command: SurfaceBitsCommand,
    ) -> Self {
        Self {
            remotefx: RfxEncoder::new(algo, quant, mode),
            desktop_size,
            headers_due: true,
            codec_id,
            command,
        }
    }

    fn set_desktop_size(&mut self, size: DesktopSize) {
        self.desktop_size = size;
        self.headers_due = true;
    }

    /// Warpgate: the message comes back from `RfxEncoder::encode` at its exact length, encoded
    /// once; there is no output buffer to size, zero or grow and refill. The rectangles are
    /// encoded side by side.
    fn encode_all(&mut self, bitmaps: &[BitmapUpdate]) -> ServerResult<Vec<UpdateFragmenter>> {
        if bitmaps.is_empty() {
            return Ok(Vec::new());
        }
        // Per [3.1.8.3.1], image mode precedes every frame with the encode headers, and video mode sends them
        // at the start of the stream; here video mode also sends them after a resize changes the channel's
        // size, as [2.2.2.2.4] lets them appear elsewhere in the stream. The frame index keeps counting,
        // since the FrameIndex of MS-RDPRFX 3.1.1 counts frames over the encoding session.
        //
        // [3.1.8.3.1]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdprfx/028ed301-385c-4b17-84ec-0a158a22c1b2
        // [2.2.2.2.4]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdprfx/bde1ce78-5d9e-44c1-8a15-5843fa12270a
        let image_mode = self.remotefx.is_image_mode();
        let headers_due = core::mem::replace(&mut self.headers_due, false);
        let first_index = self.remotefx.take_frame_indices(bitmaps.len());
        let this = &*self;
        encode_each(bitmaps, |position, bitmap| {
            let desktop_size = (image_mode || (headers_due && position == 0)).then_some(this.desktop_size);
            let frame_index = if image_mode {
                0
            } else {
                first_index.wrapping_add(u32::try_from(position).unwrap_or(u32::MAX))
            };
            let message = this
                .remotefx
                .encode(bitmap, desktop_size, frame_index)
                .map_err(ServerError::encode)
                .with_context("RemoteFX encode error")?;
            surface_bits(bitmap, this.codec_id, &message, this.command)
        })
    }
}

impl BitmapUpdateHandler for RemoteFxHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        self.encode_all(core::slice::from_ref(bitmap))?
            .pop()
            .ok_or_else(|| ServerError::reason("RemoteFX encode", "no update was encoded"))
    }
}

#[cfg(feature = "qoi")]
#[derive(Clone, Debug)]
struct QoiHandler {
    codec_id: u8,
}

#[cfg(feature = "qoi")]
impl QoiHandler {
    fn new(codec_id: u8) -> Self {
        Self { codec_id }
    }
}

#[cfg(feature = "qoi")]
impl BitmapUpdateHandler for QoiHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        let data = qoi_encode(bitmap)?;
        set_surface(bitmap, self.codec_id, &data)
    }
}

#[cfg(feature = "qoiz")]
struct QoizHandler {
    codec_id: u8,
    compressor: qoiz::Compressor,
}

#[cfg(feature = "qoiz")]
impl fmt::Debug for QoizHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QoizHandler").field("codec_id", &self.codec_id).finish()
    }
}

#[cfg(feature = "qoiz")]
impl QoizHandler {
    fn new(codec_id: u8) -> ServerResult<Self> {
        Ok(Self {
            codec_id,
            compressor: qoiz::Compressor::new()?,
        })
    }
}

#[cfg(feature = "qoiz")]
impl BitmapUpdateHandler for QoizHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        let qoi = qoi_encode(bitmap)?;
        let data = self.compressor.compress(&qoi)?;

        set_surface(bitmap, self.codec_id, &data)
    }
}

#[cfg(feature = "nscodec")]
#[derive(Clone, Debug)]
struct NsCodecHandler {
    codec_id: u8,
    color_loss_level: u8,
}

#[cfg(feature = "nscodec")]
impl NsCodecHandler {
    fn new(codec_id: u8, color_loss_level: u8) -> Self {
        Self {
            codec_id,
            color_loss_level,
        }
    }
}

#[cfg(feature = "nscodec")]
impl BitmapUpdateHandler for NsCodecHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> ServerResult<UpdateFragmenter> {
        let data = ironrdp_nscodec::encoder::encode(
            &bitmap.data,
            bitmap.width.get(),
            bitmap.height.get(),
            bitmap.stride.get(),
            bitmap.format,
            self.color_loss_level,
        );
        set_surface(bitmap, self.codec_id, &data)
    }
}

#[cfg(feature = "qoi")]
fn qoi_encode(bitmap: &BitmapUpdate) -> ServerResult<Vec<u8>> {
    use ironrdp_graphics::image_processing::PixelFormat::*;
    // Map every 4-byte input — whether it nominally has an alpha byte or
    // an "X" filler — to the 3-channel-output `*x` variant of
    // `RawChannels`. The qoi crate selects `Channels::Rgb` vs
    // `Channels::Rgba` for the QOI header from this enum: `*x` and `*r/g/b`
    // produce `Rgb`; `*a` produces `Rgba`. The `ironrdp-session` NSCodec-
    // free decode path in `fast_path.rs::qoi_apply` only supports
    // `Channels::Rgb` and explicitly drops `Channels::Rgba` frames with
    // `WARN: Unsupported RGBA QOI data`, so the previous "honest" mapping
    // (`BgrA32 -> Bgra`, etc.) produced output that no IronRDP client
    // could decode — every QOI session rendered a blank screen.
    //
    // Server-side bitmap captures are functionally opaque (the alpha byte
    // is either always 0xFF or treated as filler), so discarding it is
    // safe and matches what every successful legacy bitmap path
    // already does.
    let raw_channels = match bitmap.format {
        ARgb32 | XRgb32 => qoi::RawChannels::Xrgb,
        ABgr32 | XBgr32 => qoi::RawChannels::Xbgr,
        BgrA32 | BgrX32 => qoi::RawChannels::Bgrx,
        RgbA32 | RgbX32 => qoi::RawChannels::Rgbx,
    };
    let enc = qoi::EncoderBuilder::new(&bitmap.data, bitmap.width.get().into(), bitmap.height.get().into())
        .stride(bitmap.stride.get())
        .raw_channels(raw_channels)
        .build()
        .map_err(|e| ServerError::custom("qoi encoder build", e))?;
    enc.encode_to_vec().map_err(|e| ServerError::custom("qoi encode", e))
}

fn set_surface(bitmap: &BitmapUpdate, codec_id: u8, data: &[u8]) -> ServerResult<UpdateFragmenter> {
    surface_bits(bitmap, codec_id, data, SurfaceBitsCommand::Set)
}

fn surface_bits(
    bitmap: &BitmapUpdate,
    codec_id: u8,
    data: &[u8],
    command: SurfaceBitsCommand,
) -> ServerResult<UpdateFragmenter> {
    let destination = ExclusiveRectangle {
        left: bitmap.x,
        top: bitmap.y,
        right: bitmap.x + bitmap.width.get(),
        bottom: bitmap.y + bitmap.height.get(),
    };
    let extended_bitmap_data = ExtendedBitmapDataPdu {
        bpp: bitmap.format.bytes_per_pixel() * 8,
        width: bitmap.width.get(),
        height: bitmap.height.get(),
        codec_id,
        header: None,
        data,
    };
    let pdu = SurfaceBitsPdu {
        destination,
        extended_bitmap_data,
    };
    let cmd = match command {
        SurfaceBitsCommand::Set => SurfaceCommand::SetSurfaceBits(pdu),
        SurfaceBitsCommand::Stream => SurfaceCommand::StreamSurfaceBits(pdu),
    };
    Ok(UpdateFragmenter::new(
        UpdateCode::SurfaceCommands,
        encode_vec(&cmd).map_err(ServerError::encode)?,
    ))
}

/// Warpgate: what a client makes of the pointer updates, decoded as IronRDP's client
/// decodes them.
#[cfg(test)]
mod pointer_tests {
    use ironrdp_core::{ReadCursor, decode_cursor};
    use ironrdp_graphics::pointer::{DecodedPointer, PointerBitmapTarget};
    use ironrdp_pdu::fast_path::{FastPathHeader, FastPathUpdate, FastPathUpdatePdu, Fragmentation};
    use ironrdp_pdu::pointer::PointerUpdateData;

    use super::*;

    /// One colour per shape, B, G, R, A as the application sends it.
    const ARROW: [u8; 4] = [0x10, 0x20, 0x30, 0xff];
    const TEXT: [u8; 4] = [0xf0, 0xe0, 0xd0, 0xff];
    const RESIZE: [u8; 4] = [0x40, 0x80, 0xc0, 0xff];

    /// What the client shows after one pointer update.
    #[derive(Debug, PartialEq)]
    enum Seen {
        Shape {
            size: (u16, u16),
            hotspot: (u16, u16),
            /// The shape's colour, R, G, B, A as the client decodes it.
            rgba: [u8; 4],
            /// Sent as a Large Pointer Update rather than a New Pointer Update.
            large: bool,
        },
        Default,
        Hidden,
    }

    fn shape(size: u16, hotspot: (u16, u16), bgra: [u8; 4]) -> RGBAPointer {
        RGBAPointer {
            cache_index: 0,
            width: size,
            height: size,
            hot_x: hotspot.0,
            hot_y: hotspot.1,
            data: bgra.repeat(usize::from(size) * usize::from(size)),
        }
    }

    fn seen_shape(size: u16, hotspot: (u16, u16), [b, g, r, a]: [u8; 4], large: bool) -> Seen {
        Seen::Shape {
            size: (size, size),
            hotspot,
            rgba: [r, g, b, a],
            large,
        }
    }

    fn encoder_for(pointer_cache_size: u16, large_pointer_flags: LargePointerSupportFlags) -> UpdateEncoder {
        UpdateEncoder::new(
            DesktopSize {
                width: 1024,
                height: 768,
            },
            CmdFlags::empty(),
            UpdateEncoderCodecs::new(),
            8 * 1024 * 1024,
            pointer_cache_size,
            pointer_cache_size,
            large_pointer_flags,
        )
        .unwrap()
    }

    fn decoded(pointer: DecodedPointer, large: bool) -> Seen {
        let (first, rest) = pointer.bitmap_data.split_first_chunk::<4>().unwrap();
        assert!(rest.chunks_exact(4).all(|pixel| pixel == first), "one colour in, several out");
        Seen::Shape {
            size: (pointer.width, pointer.height),
            hotspot: (pointer.hotspot_x, pointer.hotspot_y),
            rgba: *first,
            large,
        }
    }

    /// Everything the client is sent for `update`, reassembled and decoded.
    async fn seen(encoder: &mut UpdateEncoder, update: DisplayUpdate) -> Vec<Seen> {
        let mut seen = Vec::new();
        let mut updates = encoder.update(update);
        while let Some(fragmenter) = updates.next().await {
            let mut fragmenter = fragmenter.unwrap();
            let mut buffer = vec![0; fragmenter.size_hint()];
            let mut data = Vec::new();
            while let Some(len) = fragmenter.next(&mut buffer) {
                let mut cursor = ReadCursor::new(&buffer[..len]);
                let _: FastPathHeader = decode_cursor(&mut cursor).unwrap();
                let pdu: FastPathUpdatePdu<'_> = decode_cursor(&mut cursor).unwrap();
                data.extend_from_slice(pdu.data);
                if !matches!(pdu.fragmentation, Fragmentation::Single | Fragmentation::Last) {
                    continue;
                }
                let code = pdu.update_code;
                let FastPathUpdate::Pointer(pointer) = FastPathUpdate::decode_with_code(&data, code).unwrap() else {
                    panic!("{code:?} is not a pointer update");
                };
                let target = PointerBitmapTarget::Accelerated;
                seen.push(match pointer {
                    PointerUpdateData::SetDefault => Seen::Default,
                    PointerUpdateData::SetHidden => Seen::Hidden,
                    PointerUpdateData::New(pointer) => {
                        decoded(DecodedPointer::decode_pointer_attribute(&pointer, target).unwrap(), false)
                    }
                    PointerUpdateData::Large(pointer) => {
                        decoded(DecodedPointer::decode_large_pointer_attribute(&pointer, target).unwrap(), true)
                    }
                    other => panic!("unexpected pointer update {other:?}"),
                });
                data.clear();
            }
        }
        seen
    }

    /// The default and the hidden pointer carry no data, and used to reach the client as
    /// nothing at all: it kept showing whatever shape it had last been sent, such as the
    /// text cursor after the pointer had left a text field.
    #[tokio::test]
    async fn the_text_cursor_gives_way_to_the_arrow() {
        let mut encoder = encoder_for(25, LargePointerSupportFlags::empty());
        let arrow = || DisplayUpdate::RGBAPointer(shape(32, (0, 0), ARROW));
        let text = || DisplayUpdate::RGBAPointer(shape(32, (15, 16), TEXT));

        assert_eq!(seen(&mut encoder, arrow()).await, [seen_shape(32, (0, 0), ARROW, false)]);
        assert_eq!(seen(&mut encoder, text()).await, [seen_shape(32, (15, 16), TEXT, false)]);
        assert_eq!(seen(&mut encoder, arrow()).await, [seen_shape(32, (0, 0), ARROW, false)]);
        assert_eq!(seen(&mut encoder, text()).await, [seen_shape(32, (15, 16), TEXT, false)]);
        // The target's own default pointer, or a shape Warpgate cannot use.
        assert_eq!(seen(&mut encoder, DisplayUpdate::DefaultPointer).await, [Seen::Default]);
    }

    #[tokio::test]
    async fn every_change_of_shape_or_visibility_reaches_the_client() {
        let mut encoder = encoder_for(25, LargePointerSupportFlags::empty());
        let arrow = || DisplayUpdate::RGBAPointer(shape(32, (0, 0), ARROW));
        let resize = || DisplayUpdate::RGBAPointer(shape(24, (11, 11), RESIZE));
        let text = || DisplayUpdate::RGBAPointer(shape(32, (15, 16), TEXT));

        let updates = [
            (arrow(), seen_shape(32, (0, 0), ARROW, false)),
            (resize(), seen_shape(24, (11, 11), RESIZE, false)),
            (arrow(), seen_shape(32, (0, 0), ARROW, false)),
            (text(), seen_shape(32, (15, 16), TEXT, false)),
            (DisplayUpdate::HidePointer, Seen::Hidden),
            (text(), seen_shape(32, (15, 16), TEXT, false)),
            (DisplayUpdate::DefaultPointer, Seen::Default),
            (DisplayUpdate::HidePointer, Seen::Hidden),
            (DisplayUpdate::DefaultPointer, Seen::Default),
            // The same shape twice is still sent twice: what the client shows may have
            // changed in between without the encoder knowing.
            (arrow(), seen_shape(32, (0, 0), ARROW, false)),
            (arrow(), seen_shape(32, (0, 0), ARROW, false)),
        ];
        for (update, expected) in updates {
            assert_eq!(seen(&mut encoder, update).await, [expected]);
        }
    }

    /// A shape goes in whichever update the client negotiated for its size, and as the
    /// client's default pointer when there is none, never as nothing.
    #[tokio::test]
    async fn a_shape_goes_in_the_update_the_client_takes_at_its_size() {
        let rgba = |size| DisplayUpdate::RGBAPointer(shape(size, (1, 2), ARROW));
        let large = |size| {
            let RGBAPointer {
                cache_index,
                width,
                height,
                hot_x,
                hot_y,
                data,
            } = shape(size, (1, 2), ARROW);
            DisplayUpdate::LargePointer(LargePointer {
                cache_index,
                width,
                height,
                hot_x,
                hot_y,
                data,
            })
        };
        let new_pointer = |size| [seen_shape(size, (1, 2), ARROW, false)];
        let large_pointer = |size| [seen_shape(size, (1, 2), ARROW, true)];

        // No Large Pointer Capability Set: New Pointer Updates up to 32x32.
        let mut encoder = encoder_for(25, LargePointerSupportFlags::empty());
        assert_eq!(seen(&mut encoder, rgba(32)).await, new_pointer(32));
        assert_eq!(seen(&mut encoder, rgba(48)).await, [Seen::Default]);
        assert_eq!(seen(&mut encoder, large(100)).await, [Seen::Default]);

        // Up to 96x96 in a New Pointer Update, and no Large Pointer Update.
        let mut encoder = encoder_for(25, LargePointerSupportFlags::UP_TO_96X96_PIXELS);
        assert_eq!(seen(&mut encoder, rgba(96)).await, new_pointer(96));
        assert_eq!(seen(&mut encoder, large(48)).await, new_pointer(48));
        assert_eq!(seen(&mut encoder, rgba(97)).await, [Seen::Default]);
        assert_eq!(seen(&mut encoder, large(97)).await, [Seen::Default]);

        // Both.
        let both = LargePointerSupportFlags::UP_TO_96X96_PIXELS | LargePointerSupportFlags::UP_TO_384X384_PIXELS;
        let mut encoder = encoder_for(25, both);
        assert_eq!(seen(&mut encoder, rgba(64)).await, new_pointer(64));
        assert_eq!(seen(&mut encoder, rgba(128)).await, large_pointer(128));
        assert_eq!(seen(&mut encoder, large(384)).await, large_pointer(384));
        assert_eq!(seen(&mut encoder, large(385)).await, [Seen::Default]);

        // No New Pointer Update support at all.
        let mut encoder = encoder_for(0, both);
        assert_eq!(seen(&mut encoder, rgba(32)).await, [Seen::Default]);
        assert_eq!(seen(&mut encoder, large(128)).await, [Seen::Default]);
    }
}

/// Warpgate: what a bitmap update turns into, now that all of its changed rectangles are encoded
/// together.
#[cfg(test)]
mod update_tests {
    use core::num::NonZeroUsize;

    use ironrdp_core::{ReadCursor, decode, decode_cursor};
    use ironrdp_graphics::rfx::MessageDecoder;
    use ironrdp_pdu::bitmap::BitmapUpdateData;
    use ironrdp_pdu::fast_path::{FastPathHeader, FastPathUpdatePdu, Fragmentation};

    use super::*;

    const DESKTOP: DesktopSize = DesktopSize {
        width: 640,
        height: 384,
    };

    /// A desktop-sized BGRA bitmap, `pixel(x, y)` at each pixel.
    fn desktop(pixel: impl Fn(usize, usize) -> [u8; 4]) -> BitmapUpdate {
        let (width, height) = (usize::from(DESKTOP.width), usize::from(DESKTOP.height));
        let mut data = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&pixel(x, y));
            }
        }
        BitmapUpdate {
            x: 0,
            y: 0,
            width: NonZeroU16::new(DESKTOP.width).unwrap(),
            height: NonZeroU16::new(DESKTOP.height).unwrap(),
            format: crate::PixelFormat::BgrA32,
            data: data.into(),
            stride: NonZeroUsize::new(width * 4).unwrap(),
        }
    }

    fn background(x: usize, y: usize) -> [u8; 4] {
        [(x / 3) as u8, (y / 2) as u8, 0x40, 0xff]
    }

    /// The background, with the tiles at `changed` (in 64-pixel units) painted over.
    fn with_changes(changed: &'static [(usize, usize)]) -> impl Fn(usize, usize) -> [u8; 4] {
        move |x, y| {
            if changed.contains(&(x / 64, y / 64)) {
                [0xff - (x % 256) as u8, (x * y % 256) as u8, (y % 256) as u8, 0xff]
            } else {
                background(x, y)
            }
        }
    }

    fn encoder(surface_flags: CmdFlags, remotefx: bool) -> UpdateEncoder {
        let mut codecs = UpdateEncoderCodecs::new();
        if remotefx {
            let remotefx = (EntropyBits::Rlgr3, 3, RemoteFxCodec::RemoteFx, OperatingMode::IMAGE_MODE);
            codecs.set_remotefx_codec(Some(remotefx));
        }
        UpdateEncoder::new(
            DESKTOP,
            surface_flags,
            codecs,
            8 * 1024 * 1024,
            25,
            25,
            LargePointerSupportFlags::empty(),
        )
        .unwrap()
    }

    /// Each update the client is sent for `update`: its code and its data, reassembled.
    async fn sent(encoder: &mut UpdateEncoder, update: DisplayUpdate) -> Vec<(UpdateCode, Vec<u8>)> {
        let mut sent = Vec::new();
        let mut updates = encoder.update(update);
        while let Some(fragmenter) = updates.next().await {
            let mut fragmenter = fragmenter.unwrap();
            let mut buffer = vec![0; fragmenter.size_hint()];
            let mut data = Vec::new();
            while let Some(len) = fragmenter.next(&mut buffer) {
                let mut cursor = ReadCursor::new(&buffer[..len]);
                let _: FastPathHeader = decode_cursor(&mut cursor).unwrap();
                let pdu: FastPathUpdatePdu<'_> = decode_cursor(&mut cursor).unwrap();
                data.extend_from_slice(pdu.data);
                if matches!(pdu.fragmentation, Fragmentation::Single | Fragmentation::Last) {
                    sent.push((pdu.update_code, core::mem::take(&mut data)));
                }
            }
        }
        sent
    }

    /// The destination of a surface bits command, and its RemoteFX message's tiles.
    fn remotefx_rect(data: &[u8]) -> (ExclusiveRectangle, usize) {
        let SurfaceCommand::StreamSurfaceBits(pdu) = decode::<SurfaceCommand<'_>>(data).unwrap() else {
            panic!("not a stream surface bits command");
        };
        let message = MessageDecoder::new()
            .parse(pdu.extended_bitmap_data.data)
            .unwrap();
        (pdu.destination, message.tile_count())
    }

    #[tokio::test]
    async fn each_changed_area_is_sent_once_in_order() {
        let mut encoder = encoder(CmdFlags::SET_SURFACE_BITS | CmdFlags::STREAM_SURFACE_BITS, true);
        let first = sent(&mut encoder, DisplayUpdate::Bitmap(desktop(background))).await;
        assert_eq!(first.len(), 1, "the first frame goes whole");

        // Three separate places change: three surface bits commands, in the order the diff finds
        // them, each covering exactly its tiles.
        let changed: &'static [(usize, usize)] = &[(1, 0), (2, 0), (7, 2), (0, 5)];
        let updates = sent(&mut encoder, DisplayUpdate::Bitmap(desktop(with_changes(changed)))).await;
        let rects: Vec<_> = updates
            .iter()
            .map(|(code, data)| {
                assert_eq!(*code, UpdateCode::SurfaceCommands);
                remotefx_rect(data)
            })
            .collect();
        let rect = |left, top, right, bottom| ExclusiveRectangle {
            left,
            top,
            right,
            bottom,
        };
        assert_eq!(
            rects,
            [
                (rect(64, 0, 192, 64), 2),
                (rect(448, 128, 512, 192), 1),
                (rect(0, 320, 64, 384), 1)
            ]
        );

        // Nothing changed since: nothing is sent.
        let again = sent(&mut encoder, DisplayUpdate::Bitmap(desktop(with_changes(changed)))).await;
        assert!(again.is_empty());
    }

    #[tokio::test]
    async fn a_client_without_a_shared_codec_gets_rdp6_bitmaps() {
        for surface_flags in [CmdFlags::SET_SURFACE_BITS, CmdFlags::empty()] {
            let mut encoder = encoder(surface_flags, false);
            let updates = sent(&mut encoder, DisplayUpdate::Bitmap(desktop(background))).await;
            assert_eq!(updates.len(), 1);
            let (code, data) = &updates[0];
            assert_eq!(*code, UpdateCode::Bitmap);
            let bitmap: BitmapUpdateData<'_> = decode(data).unwrap();
            // 640x384 in 64x64 tiles.
            assert_eq!(bitmap.rectangles.len(), 10 * 6);
            assert!(data.len() < 640 * 384 * 4 / 4, "{} bytes", data.len());
        }
    }

    /// The pointer goes out unchanged, whatever went before it.
    #[tokio::test]
    async fn a_pointer_update_after_a_bitmap_is_still_one_update() {
        let mut encoder = encoder(CmdFlags::SET_SURFACE_BITS | CmdFlags::STREAM_SURFACE_BITS, true);
        sent(&mut encoder, DisplayUpdate::Bitmap(desktop(background))).await;
        let updates = sent(&mut encoder, DisplayUpdate::DefaultPointer).await;
        assert_eq!(updates, [(UpdateCode::DefaultPointer, Vec::new())]);
    }
}
