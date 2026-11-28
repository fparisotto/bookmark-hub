#![cfg(feature = "integration-tests")]

mod common;

use common::test_db::{create_test_bookmark, TestDatabase};
use server::db::{bookmark, chunks, EmbeddingProfile};
use uuid::Uuid;

const TEST_EMBEDDING_DIMENSIONS: usize = 16;

/// The chunk texts that the database holds for the user, in chunk order.
async fn stored_texts(db: &TestDatabase, user_id: Uuid) -> anyhow::Result<Vec<String>> {
    let rows = db
        .pool
        .get()
        .await?
        .query(
            "SELECT chunk_text FROM bookmark_chunk WHERE user_id = $1 ORDER BY chunk_index",
            &[&user_id],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

#[tokio::test]
async fn test_bookmark_chunks_storage_and_retrieval() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;

    // Create a bookmark first
    let bookmark = create_test_bookmark(
        user_id,
        "https://example.com/rust-guide",
        "Rust Programming Guide",
        "example.com",
        None,
    );
    let text_content = "This is a comprehensive guide to Rust programming. Rust is a systems programming language...";
    let bookmark_id = &bookmark.bookmark_id;

    let bookmark_result = bookmark::save(&db.pool, &bookmark, text_content).await;

    // Handle the case where bookmark creation fails (it's okay for this test)
    if bookmark_result.is_err() {
        println!("Note: Bookmark creation skipped for chunk test");
    }

    // Test chunk storage with embeddings
    let test_chunks = vec![
        "This is a comprehensive guide to Rust programming.".to_string(),
        "Rust is a systems programming language that focuses on safety and performance."
            .to_string(),
        "Memory safety is guaranteed by Rust's ownership system.".to_string(),
    ];

    // Generate mock embeddings with a test-sized dimension.
    let embeddings: Vec<Vec<f32>> = test_chunks
        .iter()
        .map(|_| {
            (0..TEST_EMBEDDING_DIMENSIONS)
                .map(|i| (i as f32) / TEST_EMBEDDING_DIMENSIONS as f32)
                .collect()
        })
        .collect();

    let stored_chunks = chunks::store_chunks_with_embeddings(
        &db.pool,
        bookmark_id,
        user_id,
        test_chunks.clone(),
        embeddings.clone(),
    )
    .await?;

    // Verify stored chunks
    assert_eq!(stored_chunks.len(), 3);
    for (i, chunk) in stored_chunks.iter().enumerate() {
        assert_eq!(chunk.bookmark_id, *bookmark_id);
        assert_eq!(chunk.user_id, user_id);
        assert_eq!(chunk.chunk_text, test_chunks[i]);
        assert_eq!(chunk.chunk_index, i as i32);
        assert!(!chunk.chunk_id.is_nil());
    }

    assert_eq!(stored_texts(&db, user_id).await?, test_chunks);

    Ok(())
}

#[tokio::test]
async fn test_chunks_storage_overwrite() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    // Create the bookmark first
    let bookmark = create_test_bookmark(
        user_id,
        "https://example.com/overwrite",
        "Test Overwrite",
        "example.com",
        None,
    );
    let bookmark_id = &bookmark.bookmark_id;
    let _ = bookmark::save(&db.pool, &bookmark, "Test content for overwrite").await;

    // Store initial chunks
    let initial_chunks = vec!["First chunk".to_string(), "Second chunk".to_string()];
    let initial_embeddings: Vec<Vec<f32>> = initial_chunks
        .iter()
        .map(|_| vec![0.1; TEST_EMBEDDING_DIMENSIONS])
        .collect();

    let initial_stored = chunks::store_chunks_with_embeddings(
        &db.pool,
        bookmark_id,
        user_id,
        initial_chunks,
        initial_embeddings,
    )
    .await?;
    assert_eq!(initial_stored.len(), 2);

    // Store new chunks (should overwrite)
    let new_chunks = vec![
        "New first chunk".to_string(),
        "New second chunk".to_string(),
        "New third chunk".to_string(),
    ];
    let new_embeddings: Vec<Vec<f32>> = new_chunks
        .iter()
        .map(|_| vec![0.2; TEST_EMBEDDING_DIMENSIONS])
        .collect();

    let new_stored = chunks::store_chunks_with_embeddings(
        &db.pool,
        bookmark_id,
        user_id,
        new_chunks.clone(),
        new_embeddings,
    )
    .await?;
    assert_eq!(new_stored.len(), 3);

    // Verify old chunks are gone and new chunks are present
    assert_eq!(stored_texts(&db, user_id).await?, new_chunks);

    Ok(())
}

#[tokio::test]
async fn test_chunks_user_isolation() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user1_id = db.create_user().await?;
    let user2_id = db.create_user().await?;
    // Create bookmarks for both users
    let bookmark1 = create_test_bookmark(
        user1_id,
        "https://example.com/shared1",
        "User1 Title",
        "example.com",
        None,
    );
    let bookmark1_id = &bookmark1.bookmark_id;
    let _ = bookmark::save(&db.pool, &bookmark1, "User1 content").await;

    let bookmark2 = create_test_bookmark(
        user2_id,
        "https://example.com/shared2",
        "User2 Title",
        "example.com",
        None,
    );
    let bookmark2_id = &bookmark2.bookmark_id;
    let _ = bookmark::save(&db.pool, &bookmark2, "User2 content").await;

    // Store chunks for user1
    let user1_chunks = vec!["User1 chunk".to_string()];
    let user1_embeddings = vec![vec![0.1; TEST_EMBEDDING_DIMENSIONS]];

    chunks::store_chunks_with_embeddings(
        &db.pool,
        bookmark1_id,
        user1_id,
        user1_chunks,
        user1_embeddings,
    )
    .await?;

    // Store chunks for user2
    let user2_chunks = vec!["User2 chunk".to_string()];
    let user2_embeddings = vec![vec![0.2; TEST_EMBEDDING_DIMENSIONS]];

    chunks::store_chunks_with_embeddings(
        &db.pool,
        bookmark2_id,
        user2_id,
        user2_chunks,
        user2_embeddings,
    )
    .await?;

    // Verify user1 can only access their chunks
    assert_eq!(stored_texts(&db, user1_id).await?, ["User1 chunk"]);
    assert_eq!(stored_texts(&db, user2_id).await?, ["User2 chunk"]);

    let found = chunks::search_similar_chunks(
        &db.pool,
        user1_id,
        vec![0.2; TEST_EMBEDDING_DIMENSIONS],
        TEST_EMBEDDING_DIMENSIONS,
        5,
        0.0,
    )
    .await?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].chunk.chunk_text, "User1 chunk");

    Ok(())
}

#[tokio::test]
async fn test_chunks_length_mismatch_error() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;

    let chunks = vec!["Chunk 1".to_string(), "Chunk 2".to_string()];
    let embeddings = vec![vec![0.1; TEST_EMBEDDING_DIMENSIONS]]; // Only one embedding for two chunks

    let result = chunks::store_chunks_with_embeddings(
        &db.pool,
        "test_bookmark",
        user_id,
        chunks,
        embeddings,
    )
    .await;

    assert!(result.is_err());
    let error_msg = format!("{:?}", result.unwrap_err());
    assert!(error_msg.contains("mismatch") || error_msg.contains("chunks"));

    Ok(())
}

#[tokio::test]
async fn test_chunks_dimension_mismatch_error() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;

    let result = chunks::store_chunks_with_embeddings(
        &db.pool,
        "test_bookmark",
        user_id,
        vec!["Chunk 1".to_string(), "Chunk 2".to_string()],
        vec![vec![0.1; TEST_EMBEDDING_DIMENSIONS], vec![0.2; 8]],
    )
    .await;

    assert!(result.is_err());
    let error_msg = format!("{:?}", result.unwrap_err());
    assert!(error_msg.contains("same dimension") || error_msg.contains("embeddings"));

    Ok(())
}

#[tokio::test]
async fn test_search_similar_chunks_with_dynamic_dimensions() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let bookmark = create_test_bookmark(
        user_id,
        "https://example.com/vector-search",
        "Vector Search",
        "example.com",
        None,
    );
    let bookmark_id = bookmark.bookmark_id.clone();
    let text_content = "A".repeat(400);
    bookmark::save(&db.pool, &bookmark, &text_content).await?;

    server::db::reconcile_embedding_profile(
        &db.pool,
        &EmbeddingProfile {
            provider: "gemini".to_string(),
            model: "gemini-embedding-001".to_string(),
            dimensions: TEST_EMBEDDING_DIMENSIONS,
        },
    )
    .await?;

    chunks::store_chunks_with_embeddings(
        &db.pool,
        &bookmark_id,
        user_id,
        vec!["Vector search chunk".to_string()],
        vec![vec![0.5; TEST_EMBEDDING_DIMENSIONS]],
    )
    .await?;

    let results = chunks::search_similar_chunks(
        &db.pool,
        user_id,
        vec![0.5; TEST_EMBEDDING_DIMENSIONS],
        TEST_EMBEDDING_DIMENSIONS,
        5,
        0.99,
    )
    .await?;

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].chunk.chunk_text, "Vector search chunk");

    Ok(())
}
