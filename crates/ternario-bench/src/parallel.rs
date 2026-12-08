use std::thread;

use ternario_core::{
<<<<<<< HEAD
    dot_bitplane_blocks, dot_i8_slices, dot_packed5_bytes, dot_pair3bit128_blocks,
    sum_bitplane_blocks, sum_i8_slice, sum_packed5_bytes, sum_pair3bit128_blocks,
    BinaryI8Buffer, Bitplane2BitBuffer, BitplaneBlock64, Packed5TritBuffer, Pair3BitBlock128,
    Pair3BitLosslessBuffer, Pair3BitRestrictedBuffer, TernaryStorage,
=======
    count_ones_u64_slice, dot_bitplane_blocks, dot_i8_slices, dot_packed5_bytes,
    dot_pair3bit128_blocks, sum_bitplane_blocks, sum_i8_slice, sum_packed5_bytes,
    sum_pair3bit128_blocks, BinaryI8Buffer, Bitplane2BitBuffer, BitplaneBlock64,
    Packed5TritBuffer, Pair3BitBlock128, Pair3BitLosslessBuffer, Pair3BitRestrictedBuffer,
    TernaryStorage,
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
};

pub fn par_reduce_slice<T: Sync, F>(slice: &[T], threads: usize, f: F) -> i64
where
    F: Fn(&[T]) -> i64 + Sync,
{
    let n = slice.len();
    if threads <= 1 || n < 4096 {
        return f(slice);
    }
    let workers = threads.min(n);
    let chunk = n.div_ceil(workers);

    thread::scope(|s| {
        let mut iter = slice.chunks(chunk);
        let first = iter.next().unwrap_or(&[]);
        let mut handles = Vec::with_capacity(workers - 1);
        for part in iter {
            handles.push(s.spawn(|| f(part)));
        }
        let mut total = f(first);
        for h in handles {
            total += h.join().unwrap();
        }
        total
    })
}

pub fn par_reduce_pair_slices<T: Sync, F>(a: &[T], b: &[T], threads: usize, f: F) -> i64
where
    F: Fn(&[T], &[T]) -> i64 + Sync,
{
    debug_assert_eq!(a.len(), b.len());
    let n = a.len();
    if threads <= 1 || n < 4096 {
        return f(a, b);
    }
    let workers = threads.min(n);
    let chunk = n.div_ceil(workers);

    thread::scope(|s| {
        let mut iter_a = a.chunks(chunk);
        let mut iter_b = b.chunks(chunk);
        let first_a = iter_a.next().unwrap_or(&[]);
        let first_b = iter_b.next().unwrap_or(&[]);
        let mut handles = Vec::with_capacity(workers - 1);
        for (pa, pb) in iter_a.zip(iter_b) {
            handles.push(s.spawn(|| f(pa, pb)));
        }
        let mut total = f(first_a, first_b);
        for h in handles {
            total += h.join().unwrap();
        }
        total
    })
}

pub fn sum_binary(buf: &BinaryI8Buffer, threads: usize) -> i64 {
    par_reduce_slice(&buf.data, threads, sum_i8_slice)
}

pub fn dot_binary(a: &BinaryI8Buffer, b: &BinaryI8Buffer, threads: usize) -> i64 {
    par_reduce_pair_slices(&a.data, &b.data, threads, dot_i8_slices)
}

pub fn sum_bitplane(buf: &Bitplane2BitBuffer, threads: usize) -> i64 {
    par_reduce_slice(&buf.blocks, threads, sum_bitplane_blocks)
}

pub fn dot_bitplane(a: &Bitplane2BitBuffer, b: &Bitplane2BitBuffer, threads: usize) -> i64 {
    par_reduce_pair_slices(&a.blocks, &b.blocks, threads, dot_bitplane_blocks)
}

pub fn sum_pair3bit_pure(buf: &Pair3BitRestrictedBuffer, threads: usize) -> i64 {
    par_reduce_slice(&buf.blocks, threads, sum_pair3bit128_blocks)
}

pub fn dot_pair3bit_pure(
    a: &Pair3BitRestrictedBuffer,
    b: &Pair3BitRestrictedBuffer,
    threads: usize,
) -> i64 {
    par_reduce_pair_slices(&a.blocks, &b.blocks, threads, dot_pair3bit128_blocks)
}

pub fn sum_pair3bit_lossless(buf: &Pair3BitLosslessBuffer, threads: usize) -> i64 {
    if threads <= 1 {
        return buf.sum_all();
    }
    let blocks_sum = par_reduce_slice(&buf.blocks, threads, sum_pair3bit128_blocks);
<<<<<<< HEAD
    let esc_sum = par_reduce_slice(&buf.escape_words, threads, |words| {
        let mut s = 0i64;
        for &w in words {
            s += w.count_ones() as i64;
        }
        s
    });
=======
    let esc_sum = par_reduce_slice(&buf.escape_words, threads, count_ones_u64_slice);
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    blocks_sum + esc_sum
}

pub fn dot_pair3bit_lossless(
    a: &Pair3BitLosslessBuffer,
    b: &Pair3BitLosslessBuffer,
    threads: usize,
) -> i64 {
    if threads <= 1 {
        return a.dot(b);
    }
    let n_sb = a.superblock_offsets.len();
    let workers = threads.min(n_sb.max(1));
    let sb_chunk = n_sb.div_ceil(workers);

    thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers.saturating_sub(1));
        for w in 1..workers {
            let start = w * sb_chunk;
            let end = ((w + 1) * sb_chunk).min(n_sb);
            if start < end {
                handles.push(s.spawn(move || a.dot_superblock_range(b, start, end)));
            }
        }
        let first_end = sb_chunk.min(n_sb);
        let mut total = a.dot_superblock_range(b, 0, first_end);
        for h in handles {
            total += h.join().unwrap();
        }
        total
    })
}

pub fn sum_packed5(buf: &Packed5TritBuffer, threads: usize) -> i64 {
    par_reduce_slice(&buf.bytes, threads, sum_packed5_bytes)
}

pub fn dot_packed5(a: &Packed5TritBuffer, b: &Packed5TritBuffer, threads: usize) -> i64 {
    par_reduce_pair_slices(&a.bytes, &b.bytes, threads, dot_packed5_bytes)
}

pub fn sum_bitplane_raw(blocks: &[BitplaneBlock64], threads: usize) -> i64 {
    par_reduce_slice(blocks, threads, sum_bitplane_blocks)
}

pub fn dot_bitplane_raw(a: &[BitplaneBlock64], b: &[BitplaneBlock64], threads: usize) -> i64 {
    par_reduce_pair_slices(a, b, threads, dot_bitplane_blocks)
}

pub fn sum_pair3bit_raw(blocks: &[Pair3BitBlock128], threads: usize) -> i64 {
    par_reduce_slice(blocks, threads, sum_pair3bit128_blocks)
}

pub fn dot_pair3bit_raw(a: &[Pair3BitBlock128], b: &[Pair3BitBlock128], threads: usize) -> i64 {
    par_reduce_pair_slices(a, b, threads, dot_pair3bit128_blocks)
}
