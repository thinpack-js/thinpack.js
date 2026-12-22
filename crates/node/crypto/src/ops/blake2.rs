//! BLAKE2b-512 and BLAKE2s-256 from RFC 7693.
//!
//! The hash ops only see complete messages, so these are one-shot implementations rather than
//! streaming states.

const SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

const IV64: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const IV32: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

pub(super) fn blake2b512(data: &[u8]) -> [u8; 64] {
    let mut h = IV64;
    // Digest length 64, key length 0, fanout 1, depth 1.
    h[0] ^= 0x0101_0040;

    let mut counter: u128 = 0;
    if data.is_empty() {
        compress_b(&mut h, &[0; 128], 0, true);
    } else {
        let mut blocks = data.chunks(128).peekable();
        while let Some(chunk) = blocks.next() {
            let last = blocks.peek().is_none();
            counter += chunk.len() as u128;
            let mut block = [0u8; 128];
            block[..chunk.len()].copy_from_slice(chunk);
            compress_b(&mut h, &block, counter, last);
        }
    }

    let mut out = [0u8; 64];
    for (word, bytes) in h.iter().zip(out.as_chunks_mut::<8>().0) {
        *bytes = word.to_le_bytes();
    }
    out
}

pub(super) fn blake2s256(data: &[u8]) -> [u8; 32] {
    let mut h = IV32;
    // Digest length 32, key length 0, fanout 1, depth 1.
    h[0] ^= 0x0101_0020;

    let mut counter: u64 = 0;
    if data.is_empty() {
        compress_s(&mut h, &[0; 64], 0, true);
    } else {
        let mut blocks = data.chunks(64).peekable();
        while let Some(chunk) = blocks.next() {
            let last = blocks.peek().is_none();
            counter += chunk.len() as u64;
            let mut block = [0u8; 64];
            block[..chunk.len()].copy_from_slice(chunk);
            compress_s(&mut h, &block, counter, last);
        }
    }

    let mut out = [0u8; 32];
    for (word, bytes) in h.iter().zip(out.as_chunks_mut::<4>().0) {
        *bytes = word.to_le_bytes();
    }
    out
}

fn compress_b(h: &mut [u64; 8], block: &[u8; 128], counter: u128, last: bool) {
    let mut m = [0u64; 16];
    for (word, bytes) in m.iter_mut().zip(block.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*bytes);
    }

    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&IV64);
    let low = u64::try_from(counter & u128::from(u64::MAX)).expect("low 64 bits fit");
    let high = u64::try_from(counter >> 64).expect("high 64 bits fit");
    v[12] ^= low;
    v[13] ^= high;
    if last {
        v[14] = !v[14];
    }

    for sigma in SIGMA {
        mix_b(&mut v, 0, 4, 8, 12, m[sigma[0]], m[sigma[1]]);
        mix_b(&mut v, 1, 5, 9, 13, m[sigma[2]], m[sigma[3]]);
        mix_b(&mut v, 2, 6, 10, 14, m[sigma[4]], m[sigma[5]]);
        mix_b(&mut v, 3, 7, 11, 15, m[sigma[6]], m[sigma[7]]);
        mix_b(&mut v, 0, 5, 10, 15, m[sigma[8]], m[sigma[9]]);
        mix_b(&mut v, 1, 6, 11, 12, m[sigma[10]], m[sigma[11]]);
        mix_b(&mut v, 2, 7, 8, 13, m[sigma[12]], m[sigma[13]]);
        mix_b(&mut v, 3, 4, 9, 14, m[sigma[14]], m[sigma[15]]);
    }

    for index in 0..8 {
        h[index] ^= v[index] ^ v[index + 8];
    }
}

const fn mix_b(
    state: &mut [u64; 16],
    a_index: usize,
    b_index: usize,
    c_index: usize,
    d_index: usize,
    x: u64,
    y: u64,
) {
    state[a_index] = state[a_index].wrapping_add(state[b_index]).wrapping_add(x);
    state[d_index] = (state[d_index] ^ state[a_index]).rotate_right(32);
    state[c_index] = state[c_index].wrapping_add(state[d_index]);
    state[b_index] = (state[b_index] ^ state[c_index]).rotate_right(24);
    state[a_index] = state[a_index].wrapping_add(state[b_index]).wrapping_add(y);
    state[d_index] = (state[d_index] ^ state[a_index]).rotate_right(16);
    state[c_index] = state[c_index].wrapping_add(state[d_index]);
    state[b_index] = (state[b_index] ^ state[c_index]).rotate_right(63);
}

fn compress_s(h: &mut [u32; 8], block: &[u8; 64], counter: u64, last: bool) {
    let mut m = [0u32; 16];
    for (word, bytes) in m.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*bytes);
    }

    let mut v = [0u32; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&IV32);
    let low = u32::try_from(counter & u64::from(u32::MAX)).expect("low 32 bits fit");
    let high = u32::try_from(counter >> 32).expect("high 32 bits fit");
    v[12] ^= low;
    v[13] ^= high;
    if last {
        v[14] = !v[14];
    }

    for sigma in &SIGMA[..10] {
        mix_s(&mut v, 0, 4, 8, 12, m[sigma[0]], m[sigma[1]]);
        mix_s(&mut v, 1, 5, 9, 13, m[sigma[2]], m[sigma[3]]);
        mix_s(&mut v, 2, 6, 10, 14, m[sigma[4]], m[sigma[5]]);
        mix_s(&mut v, 3, 7, 11, 15, m[sigma[6]], m[sigma[7]]);
        mix_s(&mut v, 0, 5, 10, 15, m[sigma[8]], m[sigma[9]]);
        mix_s(&mut v, 1, 6, 11, 12, m[sigma[10]], m[sigma[11]]);
        mix_s(&mut v, 2, 7, 8, 13, m[sigma[12]], m[sigma[13]]);
        mix_s(&mut v, 3, 4, 9, 14, m[sigma[14]], m[sigma[15]]);
    }

    for index in 0..8 {
        h[index] ^= v[index] ^ v[index + 8];
    }
}

const fn mix_s(
    state: &mut [u32; 16],
    a_index: usize,
    b_index: usize,
    c_index: usize,
    d_index: usize,
    x: u32,
    y: u32,
) {
    state[a_index] = state[a_index].wrapping_add(state[b_index]).wrapping_add(x);
    state[d_index] = (state[d_index] ^ state[a_index]).rotate_right(16);
    state[c_index] = state[c_index].wrapping_add(state[d_index]);
    state[b_index] = (state[b_index] ^ state[c_index]).rotate_right(12);
    state[a_index] = state[a_index].wrapping_add(state[b_index]).wrapping_add(y);
    state[d_index] = (state[d_index] ^ state[a_index]).rotate_right(8);
    state[c_index] = state[c_index].wrapping_add(state[d_index]);
    state[b_index] = (state[b_index] ^ state[c_index]).rotate_right(7);
}

#[cfg(test)]
mod tests {
    use super::{blake2b512, blake2s256};

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;

        bytes.iter().fold(String::new(), |mut output, byte| {
            write!(&mut output, "{byte:02x}").expect("write to String");
            output
        })
    }

    #[test]
    fn blake2b512_matches_rfc7693_and_node_vectors() {
        assert_eq!(
            hex(&blake2b512(b"")),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419\
             d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            hex(&blake2b512(b"abc")),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d\
             17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        assert_eq!(
            hex(&blake2b512(&[b'a'; 128])),
            "fc6c71f688f43ea7d60817478808f3cac753e61571865c95adbc2d9122c943a7\
             6b92c2cb1047ef3fe7bf6e436ec1d0a99a9e5b216780bf7fed9d7ca91d3a8f3b"
        );
        assert_eq!(
            hex(&blake2b512(&[b'a'; 129])),
            "55e6e0eb418149a8af92fd9ddc99254781b2f522a131b4f4d984404b71a00e11\
             67b8124d5dcddd4c6977b299392335d6edd303da6d344d74bbef2d38101b232b"
        );
    }

    #[test]
    fn blake2s256_matches_rfc7693_and_node_vectors() {
        assert_eq!(
            hex(&blake2s256(b"")),
            "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9"
        );
        assert_eq!(
            hex(&blake2s256(b"abc")),
            "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
        );
        assert_eq!(
            hex(&blake2s256(&[b'a'; 64])),
            "651d2f5f20952eacaea2fba2f2af2bcd633e511ea2d2e4c9ae2ac0d9ffb7b252"
        );
        assert_eq!(
            hex(&blake2s256(&[b'a'; 65])),
            "045f8ae18932119bd051ac7ba5c73db59892055fad5c32f82d79a6543d92a497"
        );
        assert_eq!(
            hex(&blake2s256(&[b'a'; 128])),
            "3ac477e27353f9019b81694afe60c8049403784f91a58288428ea318bfa82809"
        );
        assert_eq!(
            hex(&blake2s256(&[b'a'; 129])),
            "94f03f8feba7e07dd91153d178bb2d254e8cfd445024a77071f9329200d9517c"
        );
    }
}
