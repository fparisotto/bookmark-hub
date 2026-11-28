use chrono::{DateTime, Utc};
use deadpool_postgres::GenericClient;
use pgvector::Vector;
use postgres_from_row::FromRow;
use shared::{Bookmark, BookmarkChunk};
use tracing::debug;
use uuid::Uuid;

use super::PgPool;
use crate::error::{Error, Result};

/// A chunk near a query vector, with its bookmark.
#[derive(Debug, Clone)]
pub struct ChunkMatch {
    pub chunk: BookmarkChunk,
    pub bookmark: Bookmark,
    /// Cosine similarity to the query, 1 for the same direction.
    pub similarity_score: f64,
}

#[derive(Debug, FromRow)]
struct RowBookmarkChunk {
    chunk_id: Uuid,
    bookmark_id: String,
    user_id: Uuid,
    chunk_text: String,
    chunk_index: i32,
    created_at: DateTime<Utc>,
    updated_at: Option<DateTime<Utc>>,
}

impl From<RowBookmarkChunk> for BookmarkChunk {
    fn from(row: RowBookmarkChunk) -> Self {
        Self {
            chunk_id: row.chunk_id,
            bookmark_id: row.bookmark_id,
            user_id: row.user_id,
            chunk_text: row.chunk_text,
            chunk_index: row.chunk_index,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

pub async fn store_chunks_with_embeddings(
    pool: &PgPool,
    bookmark_id: &str,
    user_id: Uuid,
    chunks: Vec<String>,
    embeddings: Vec<Vec<f32>>,
) -> Result<Vec<BookmarkChunk>> {
    if chunks.len() != embeddings.len() {
        return Err(Error::bad_request([(
            "chunks",
            "Chunks and embeddings length mismatch",
        )]));
    }

    let expected_dimensions = embeddings.first().map(Vec::len);
    if embeddings
        .iter()
        .any(|embedding| Some(embedding.len()) != expected_dimensions)
    {
        return Err(Error::bad_request([(
            "embeddings",
            "Embeddings must all use the same dimension",
        )]));
    }

    let client = pool.get().await?;

    // Delete existing chunks for this bookmark
    let _rows = client
        .execute(
            "DELETE FROM bookmark_chunk WHERE bookmark_id = $1 AND user_id = $2",
            &[&bookmark_id, &user_id],
        )
        .await?;

    debug!(
        bookmark_id,
        user_id = %user_id,
        chunk_count = chunks.len(),
        "Deleted existing chunks, inserting new ones"
    );

    let mut stored_chunks = Vec::new();

    for (index, (chunk_text, embedding)) in chunks.into_iter().zip(embeddings).enumerate() {
        let row = client
            .query_one(
                r#"
                INSERT INTO bookmark_chunk (bookmark_id, user_id, chunk_text, chunk_index, embedding)
                VALUES ($1, $2, $3, $4, $5)
                RETURNING chunk_id, bookmark_id, user_id, chunk_text, chunk_index, created_at, updated_at
                "#,
                &[&bookmark_id, &user_id, &chunk_text, &(index as i32), &Vector::from(embedding)],
            )
            .await?;

        let chunk_row = RowBookmarkChunk::try_from_row(&row).map_err(Error::from)?;
        stored_chunks.push(BookmarkChunk::from(chunk_row));
    }

    debug!(
        bookmark_id,
        user_id = %user_id,
        stored_count = stored_chunks.len(),
        "Successfully stored chunks with embeddings"
    );

    Ok(stored_chunks)
}

pub async fn search_similar_chunks(
    pool: &PgPool,
    user_id: Uuid,
    query_embedding: Vec<f32>,
    embedding_dimensions: usize,
    limit: usize,
    similarity_threshold: f64,
) -> Result<Vec<ChunkMatch>> {
    let client = pool.get().await?;
    let statement = format!(
        r#"
            SELECT 
                c.chunk_id, c.bookmark_id, c.user_id, c.chunk_text, 
                c.chunk_index, c.created_at, c.updated_at,
                b.url, b.domain, b.title, b.tags, b.summary, 
                b.created_at as bookmark_created_at, b.updated_at as bookmark_updated_at,
                1 - ((c.embedding::vector({embedding_dimensions})) <=> $2) as similarity_score
            FROM bookmark_chunk c
            INNER JOIN bookmark b ON c.bookmark_id = b.bookmark_id AND c.user_id = b.user_id
            WHERE c.user_id = $1 
            AND 1 - ((c.embedding::vector({embedding_dimensions})) <=> $2) >= $3
            ORDER BY (c.embedding::vector({embedding_dimensions})) <=> $2
            LIMIT $4
        "#
    );

    let rows = client
        .query(
            &statement,
            &[
                &user_id,
                &Vector::from(query_embedding),
                &similarity_threshold,
                &(limit as i64),
            ],
        )
        .await?;

    let mut matches = Vec::new();
    for row in rows {
        let chunk = BookmarkChunk {
            chunk_id: row.get("chunk_id"),
            bookmark_id: row.get("bookmark_id"),
            user_id: row.get("user_id"),
            chunk_text: row.get("chunk_text"),
            chunk_index: row.get("chunk_index"),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        };

        let bookmark = Bookmark {
            bookmark_id: row.get("bookmark_id"),
            user_id: row.get("user_id"),
            url: row.get("url"),
            domain: row.get("domain"),
            title: row.get("title"),
            tags: row.get("tags"),
            summary: row.get("summary"),
            created_at: row.get("bookmark_created_at"),
            updated_at: row.get("bookmark_updated_at"),
        };

        matches.push(ChunkMatch {
            chunk,
            bookmark,
            similarity_score: row.get("similarity_score"),
        });
    }

    debug!(
        user_id = %user_id,
        matches_found = matches.len(),
        similarity_threshold,
        "Found similar chunks"
    );

    Ok(matches)
}
