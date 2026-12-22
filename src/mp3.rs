//! The MP3 bit rates a download may ask for (`mp3_bitrate` in a link's options). The encoding itself is
//! `mux::audio` (pure Rust); the LAME wrapper Maglev's Android app used is gone, so no C codec is built.

/// The constant bit rates on offer, in kbps. `0` (Variable) is the other choice.
const CONSTANT_KBPS: [u32; 5] = [96, 128, 192, 256, 320];

/// True for `0` (Variable) or one of the constant bit rates (96, 128, 192, 256, 320 kbps).
pub fn kbps_allowed(kbps: u32) -> bool {
    kbps == 0 || CONSTANT_KBPS.contains(&kbps)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rates() {
        assert!(super::kbps_allowed(0) && super::kbps_allowed(320) && !super::kbps_allowed(100));
    }
}
