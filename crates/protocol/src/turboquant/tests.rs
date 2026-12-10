use super::codebook::{BitReader, BitWriter};
use super::*;
use std::str::FromStr;

#[test]
fn f16_bit_conversion_handles_special_and_subnormal_values() {
    assert_eq!(f16_bits_to_f32(f32_to_f16_bits(0.0)), 0.0);
    assert!(f16_bits_to_f32(f32_to_f16_bits(-0.0)).is_sign_negative());
    assert_eq!(f16_bits_to_f32(f32_to_f16_bits(1.5)), 1.5);
    assert!((f16_bits_to_f32(f32_to_f16_bits(-12.25)) + 12.25).abs() < 1e-3);

    // Subnormal round-trip preserves order of magnitude
    let sub = 1e-5f32;
    let rt = f16_bits_to_f32(f32_to_f16_bits(sub));
    assert!((rt - sub).abs() < 1e-6, "subnormal got {rt}");

    // Finite overflow clamps to max finite f16 instead of Inf
    let clamped = f16_bits_to_f32(f32_to_f16_bits(100_000.0));
    assert!(clamped.is_finite() && clamped > 60_000.0);

    assert!(f16_bits_to_f32(f32_to_f16_bits(f32::INFINITY)).is_infinite());
    assert!(f16_bits_to_f32(f32_to_f16_bits(f32::NAN)).is_nan());
}

#[test]
fn bit_writer_and_reader_round_trip_mixed_widths() {
    let mut writer = BitWriter::with_capacity_bits(23 + 5 + 3);
    writer.write_bits(0x5A_3211, 23);
    writer.write_bits(19, 5);
    writer.write_bits(6, 3);
    let bytes = writer.finish();

    let mut reader = BitReader::new(&bytes);
    assert_eq!(reader.read_bits(23), 0x5A_3211);
    assert_eq!(reader.read_bits(5), 19);
    assert_eq!(reader.read_bits(3), 6);
}

#[test]
fn kv_quant_mode_from_str_parses_aliases_and_rejects_unknown() {
    assert_eq!(KvQuantMode::from_str("auto").unwrap(), KvQuantMode::Auto);
    assert_eq!(
        KvQuantMode::from_str("TQ").unwrap(),
        KvQuantMode::TurboQuant
    );
    assert_eq!(KvQuantMode::from_str("none").unwrap(), KvQuantMode::Fp16);
    assert!(KvQuantMode::from_str("invalid").is_err());
    assert_eq!(KvQuantMode::Auto.capacity_multiplier(false), 4.8);
    assert_eq!(KvQuantMode::Auto.capacity_multiplier(true), 1.0);
}

#[test]
fn hadamard_int4_round_trip_preserves_outlier_rows() {
    let mut row = vec![0.1f32; 64];
    row[7] = 42.0;
    row[31] = -36.0;
    let (packed, scales, padded) = hadamard_int4_quantize(&row, 64, 32);
    assert_eq!(padded, 64);
    assert_eq!(scales.len(), 2);
    let restored = hadamard_int4_dequantize(&packed, &scales, 1, 64, 32);
    assert_eq!(restored.len(), 64);

    let dot: f32 = row.iter().zip(&restored).map(|(a, b)| a * b).sum();
    let na = row.iter().map(|v| v * v).sum::<f32>().sqrt();
    let nb = restored.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!(dot / (na * nb) > 0.99, "cosine {}", dot / (na * nb));
}

#[test]
fn kv_session_snapshot_slice_layers_extracts_subrange() {
    let make_batch = |tag: u8| TurboQuantBatch {
        count: 2,
        orig_dim: 32,
        precision: TurboQuantPrecision::Standard3p5Bit,
        norms_f16: vec![100, 101],
        qjl_scales_u8: vec![tag, tag + 1],
        polar_data: bytes::Bytes::from(vec![tag; 16]),
        qjl_data: bytes::Bytes::from(vec![tag; 8]),
        polar_row_bytes: 8,
        qjl_row_bytes: 4,
    };
    let snap = KvSessionSnapshot {
        layer_range: crate::LayerRange { start: 0, end: 4 },
        seq_len: 2,
        n_kv_heads: 1,
        head_dim: 32,
        layers: vec![
            (make_batch(1), make_batch(2)),
            (make_batch(3), make_batch(4)),
            (make_batch(5), make_batch(6)),
            (make_batch(7), make_batch(8)),
        ],
    };
    let upper = snap.slice_layers(2, 4).expect("valid subslice");
    assert_eq!(upper.layer_range, crate::LayerRange { start: 2, end: 4 });
    assert_eq!(upper.layers.len(), 2);
    assert_eq!(upper.layers[0], snap.layers[2]);
    assert_eq!(upper.layers[1], snap.layers[3]);
    assert!(snap.slice_layers(2, 5).is_none());
    assert!(snap.slice_layers(3, 3).is_none());
}
