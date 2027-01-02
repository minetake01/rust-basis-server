//! Zstd dictionary codec for avatar bundles, byte-compatible with
//! `BasisAvatarBundleZstd` (magicless frame, no content size, no checksum, no dictionary id).

use std::cell::RefCell;
use std::ffi::c_void;

pub const GENERATION: u8 = 1;
pub const DICTIONARY: &[u8] = include_bytes!("avatar_bundle_dictionary.bin");

const MAGICLESS: i32 = 1;
const FORMAT_C: u32 = 10; // ZSTD_c_experimentalParam2
const FORMAT_D: u32 = 1000; // ZSTD_d_experimentalParam1
const CONTENT_SIZE_FLAG: u32 = 200;
const CHECKSUM_FLAG: u32 = 201;
const DICT_ID_FLAG: u32 = 202;

fn is_error(code: usize) -> bool {
    unsafe { zstd_sys::ZSTD_isError(code) != 0 }
}

/// A context that has digested the dictionary. That takes far longer than to compress a bundle, so
/// each thread keeps its own.
struct Compressor {
    context: *mut zstd_sys::ZSTD_CCtx,
    level: i32,
}

thread_local! {
    static COMPRESSOR: RefCell<Option<Compressor>> = const { RefCell::new(None) };
}

impl Compressor {
    fn new(level: i32) -> Option<Self> {
        // SAFETY: the context is checked before use, and zstd copies the dictionary.
        unsafe {
            let context = zstd_sys::ZSTD_createCCtx();
            if context.is_null() {
                return None;
            }
            // From here on dropping it frees the context.
            let compressor = Self { context, level };
            let set = |parameter: u32, value: i32| {
                let parameter = std::mem::transmute::<u32, zstd_sys::ZSTD_cParameter>(parameter);
                let code = zstd_sys::ZSTD_CCtx_setParameter(context, parameter, value);
                !is_error(code)
            };
            let configured = set(100, level)
                && set(FORMAT_C, MAGICLESS)
                && set(CONTENT_SIZE_FLAG, 0)
                && set(CHECKSUM_FLAG, 0)
                && set(DICT_ID_FLAG, 0);
            let loaded = !is_error(zstd_sys::ZSTD_CCtx_loadDictionary(
                context,
                DICTIONARY.as_ptr() as *const c_void,
                DICTIONARY.len(),
            ));
            (configured && loaded).then_some(compressor)
        }
    }

    /// Appends to `out`.
    fn compress(&mut self, raw: &[u8], out: &mut Vec<u8>) -> bool {
        let start = out.len();
        // SAFETY: both buffers are as long as stated, and the context is only used here.
        let written = unsafe {
            out.resize(start + zstd_sys::ZSTD_compressBound(raw.len()), 0);
            zstd_sys::ZSTD_compress2(
                self.context,
                out[start..].as_mut_ptr() as *mut c_void,
                out.len() - start,
                raw.as_ptr() as *const c_void,
                raw.len(),
            )
        };
        let done = written != 0 && !is_error(written);
        out.truncate(start + if done { written } else { 0 });
        done
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: it came from `ZSTD_createCCtx` and is freed once.
        unsafe {
            zstd_sys::ZSTD_freeCCtx(self.context);
        }
    }
}

/// Appends `raw` to `out` as a magicless dictionary frame. `false` if that does not work.
pub fn compress(raw: &[u8], level: i32, out: &mut Vec<u8>) -> bool {
    if DICTIONARY.is_empty() {
        return false;
    }
    COMPRESSOR.with_borrow_mut(|kept| {
        if kept.as_ref().is_none_or(|kept| kept.level != level) {
            *kept = Compressor::new(level);
        }
        let done = kept.as_mut().is_some_and(|kept| kept.compress(raw, out));
        if !done {
            // What failed once is not to be trusted again.
            *kept = None;
        }
        done
    })
}

/// Decompresses a magicless dictionary frame, bounded by `max_output`.
pub fn decompress(data: &[u8], max_output: usize) -> Option<Vec<u8>> {
    if DICTIONARY.is_empty() {
        return None;
    }
    unsafe {
        let context = zstd_sys::ZSTD_createDCtx();
        if context.is_null() {
            return None;
        }
        let format = zstd_sys::ZSTD_DCtx_setParameter(
            context,
            std::mem::transmute::<u32, zstd_sys::ZSTD_dParameter>(FORMAT_D),
            MAGICLESS,
        );
        let loaded = !is_error(zstd_sys::ZSTD_DCtx_loadDictionary(
            context,
            DICTIONARY.as_ptr() as *const c_void,
            DICTIONARY.len(),
        ));
        let mut output = vec![0u8; max_output];
        let written = if !is_error(format) && loaded {
            zstd_sys::ZSTD_decompressDCtx(
                context,
                output.as_mut_ptr() as *mut c_void,
                output.len(),
                data.as_ptr() as *const c_void,
                data.len(),
            )
        } else {
            usize::MAX
        };
        zstd_sys::ZSTD_freeDCtx(context);
        if written == usize::MAX || is_error(written) {
            return None;
        }
        output.truncate(written);
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compress(raw: &[u8], level: i32) -> Option<Vec<u8>> {
        let mut out = vec![9];
        super::compress(raw, level, &mut out).then(|| out.split_off(1))
    }

    #[test]
    fn round_trips_against_the_embedded_dictionary() {
        let raw = b"avatar bundle payload with dictionary references".repeat(4);
        let compressed = compress(&raw, -2).expect("compress");
        assert!(!compressed.is_empty());
        let decoded = decompress(&compressed, raw.len()).expect("decompress");
        assert_eq!(decoded, raw);
    }

    #[test]
    fn a_kept_context_compresses_like_a_new_one() {
        let raw = |seed: usize| -> Vec<u8> {
            let bytes = (0..1200).map(|i| (i * seed % 251) as u8 & 0x3F);
            bytes.collect()
        };
        for (seed, level) in [(1, -2), (7, -2), (7, 3), (1, 3), (13, -2)] {
            let kept = compress(&raw(seed), level).unwrap();
            let mut new = Vec::new();
            assert!(Compressor::new(level)
                .unwrap()
                .compress(&raw(seed), &mut new));
            assert_eq!(kept, new, "{seed} {level}");
        }
    }

    #[test]
    fn rejects_output_larger_than_the_bound() {
        let raw = vec![7u8; 512];
        let compressed = compress(&raw, -2).expect("compress");
        assert!(decompress(&compressed, 128).is_none());
    }
}
