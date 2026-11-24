//! Binary-quantized Hamming + flat int8 slab kernels: exactness pins for
//! the Arch1/Arch2 vector wirings (v5 §8.4.1).

use super::{dot_q8_flat, hamming_distance, top_k_q8_slab};

#[test]
fn hamming_identical_is_zero() {
    assert_eq!(hamming_distance(&[0b1010_1010], &[0b1010_1010]), 0);
}

#[test]
fn hamming_counts_bits() {
    assert_eq!(hamming_distance(&[0xFF], &[0x00]), 8);
    assert_eq!(hamming_distance(&[0b1100], &[0b1010]), 2);
}

#[test]
fn hamming_length_mismatch_is_max() {
    assert_eq!(hamming_distance(&[0xFF], &[0xFF, 0x00]), u32::MAX);
    assert_eq!(hamming_distance(&[], &[]), 0);
}

#[test]
fn dot_q8_flat_matches_scalar() {
    let flat: Vec<i8> = vec![1, 2, 3, -4, 5, 6];
    assert_eq!(dot_q8_flat(&flat, 3, 0, &[1, 0, 0]), 1);
    assert_eq!(dot_q8_flat(&flat, 3, 1, &[0, 1, 0]), 5);
}

#[test]
fn dot_q8_flat_rejects_bad_row() {
    let flat: Vec<i8> = vec![1, 2, 3];
    assert_eq!(dot_q8_flat(&flat, 3, 5, &[1, 0, 0]), 0);
    assert_eq!(dot_q8_flat(&flat, 0, 0, &[1]), 0);
}

#[test]
fn top_k_slab_orders_by_dot_desc() {
    let flat: Vec<i8> = vec![1, 0, 0, 0, 1, 0, 0, 0, 1];
    let top = top_k_q8_slab(&flat, 3, 3, &[1, 1, 0], 2);
    assert_eq!(top.len(), 2);
    assert!(top[0].1 >= top[1].1);
    assert!(top.iter().any(|(row, _)| *row == 0 || *row == 1));
}
