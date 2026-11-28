#![cfg(feature = "integration-tests")]

mod common;

use common::test_db::{create_test_bookmark, TestDatabase};
use server::db::{bookmark, chunks, EmbeddingProfile};
use server::tools::semantic_matches;

const DIMENSIONS: usize = 16;

fn unit_vector(axis: usize) -> Vec<f32> {
    let mut vector = vec![0.0; DIMENSIONS];
    vector[axis] = 1.0;
    vector
}

#[tokio::test]
async fn semantic_matches_ranks_chunks_and_isolates_users() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let other_user_id = db.create_user().await?;
    server::db::reconcile_embedding_profile(
        &db.pool,
        &EmbeddingProfile {
            provider: "gemini".to_string(),
            model: "gemini-embedding-001".to_string(),
            dimensions: DIMENSIONS,
        },
    )
    .await?;

    let mine = create_test_bookmark(
        user_id,
        "https://example.com/rust",
        "Rust Notes",
        "example.com",
        None,
    );
    bookmark::save(&db.pool, &mine, &"a".repeat(400)).await?;
    // The second chunk is at 45 degrees from the query, so its score is
    // about 0.71.
    let mut diagonal = unit_vector(0);
    diagonal[1] = 1.0;
    chunks::store_chunks_with_embeddings(
        &db.pool,
        &mine.bookmark_id,
        user_id,
        vec![
            "exact".to_string(),
            "near".to_string(),
            "unrelated".to_string(),
        ],
        vec![unit_vector(0), diagonal, unit_vector(2)],
    )
    .await?;

    let theirs = create_test_bookmark(
        other_user_id,
        "https://example.com/other",
        "Other",
        "example.com",
        None,
    );
    bookmark::save(&db.pool, &theirs, &"b".repeat(400)).await?;
    chunks::store_chunks_with_embeddings(
        &db.pool,
        &theirs.bookmark_id,
        other_user_id,
        vec!["foreign".to_string()],
        vec![unit_vector(0)],
    )
    .await?;

    let result =
        semantic_matches(&db.pool, user_id, unit_vector(0), DIMENSIONS, None, None).await?;
    let matches = result["matches"].as_array().unwrap();
    let texts: Vec<_> = matches.iter().map(|m| &m["chunk_text"]).collect();
    assert_eq!(texts, ["exact", "near"]);
    assert_eq!(matches[0]["bookmark_id"], mine.bookmark_id.as_str());
    assert_eq!(matches[0]["title"], "Rust Notes");
    assert_eq!(matches[0]["url"], "https://example.com/rust");
    assert_eq!(matches[0]["chunk_index"], 0);
    assert!(matches[0]["score"].as_f64().unwrap() > 0.99);

    let strict = semantic_matches(
        &db.pool,
        user_id,
        unit_vector(0),
        DIMENSIONS,
        None,
        Some(0.9),
    )
    .await?;
    assert_eq!(strict["matches"].as_array().unwrap().len(), 1);

    let one = semantic_matches(
        &db.pool,
        user_id,
        unit_vector(0),
        DIMENSIONS,
        Some(1),
        Some(-1.0),
    )
    .await?;
    assert_eq!(one["matches"].as_array().unwrap().len(), 1);
    assert_eq!(one["matches"][0]["chunk_text"], "exact");

    Ok(())
}
