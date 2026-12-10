use super::*;

#[tokio::test]
async fn test_standalone_in_memory_builder_and_shutdown() {
    let node = SwarmNodeBuilder::new()
        .listen_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
        .add_in_memory_document(
            "intro",
            "Harmony Sovereign embeds federated RAG inside Rust services.",
        )
        .build()
        .await
        .expect("build standalone node");

    assert!(!node.peer_id().is_empty());
    assert_ne!(node.local_addr().port(), 0);
    let stats = node.stats();
    assert_eq!(stats.indexed_chunks, 1);
    assert_eq!(stats.lsh_centroids, 1);
    assert_eq!(stats.served_rag_queries, 0);

    node.shutdown().await.expect("shutdown");
}
