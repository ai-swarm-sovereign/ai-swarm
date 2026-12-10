use super::*;

#[test]
fn test_layer_range_contains() {
    let range = LayerRange::new(8, 16).unwrap();
    assert!(range.contains(8));
    assert!(range.contains(15));
    assert!(!range.contains(7));
    assert!(!range.contains(16));
}

#[test]
fn test_layer_range_layer_count() {
    let range = LayerRange::new(0, 32).unwrap();
    assert_eq!(range.layer_count(), 32);
}

#[test]
fn test_tensor_payload_total_elements() {
    let payload = TensorPayload::new(vec![2, 512, 4096], DataType::Fp32, vec![]);
    assert_eq!(payload.total_elements(), 2 * 512 * 4096);
}

#[test]
fn work_receipt_signature_verification_round_trip() {
    let signing = SigningKey::from_bytes(&[7u8; 32]);
    let verify = signing.verifying_key();
    let mut receipt = WorkReceipt::unsigned(
        "peer-a".to_string(),
        SessionId(9),
        LayerRange { start: 8, end: 16 },
        4,
        1_700_000,
    );
    receipt.sign(&signing);
    assert!(receipt.verify(&verify));

    let mut tampered = receipt.clone();
    tampered.verified_tokens += 1;
    assert!(!tampered.verify(&verify));
}

#[test]
fn kv_compass_chain_hashes_and_bloom_filter_round_trip() {
    let tokens: Vec<u32> = (10..50).collect();
    let hashes = compute_kv_block_chain_hashes(0xDEAD_BEEF, 16, &tokens);
    assert_eq!(hashes.len(), 2);

    let bloom = kv_bloom_from_hashes(&hashes);
    assert_eq!(bloom.len(), KV_COMPASS_BLOOM_WORDS);
    assert!(kv_bloom_contains(&bloom, hashes[0]));
    assert!(kv_bloom_contains(&bloom, hashes[1]));
    assert!(!kv_bloom_contains(&[], hashes[0]));
    assert!(kv_bloom_from_hashes(&[]).is_empty());

    // Different vocab fingerprint changes chain hashes cleanly.
    let other = compute_kv_block_chain_hashes(0x1234, 16, &tokens);
    assert_ne!(other, hashes);
}
