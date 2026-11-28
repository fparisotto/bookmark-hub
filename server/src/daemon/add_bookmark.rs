use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use flate2::write::GzEncoder;
use flate2::Compression;
use futures::future::join_all;
use lol_html::{element, rewrite_str, RewriteStrSettings};
use reqwest::{Client, Client as HttpClient};
use shared::{Bookmark, BookmarkTask, BookmarkTaskStatus};
use tracing::{debug, error, info, warn};
use url::Url;
use uuid::Uuid;

use super::DAEMON_IDLE_SLEEP;
use crate::bookmark_identity::{canonicalize_url, domain_from_url, make_bookmark_id};
use crate::chrome_client::{ChromeClient, ChromeConnection};
use crate::db::{self, PgPool};
use crate::{readability, Config};

const TASK_MAX_RETRIES: i16 = 5;

#[derive(Debug, Clone)]
#[allow(dead_code)] // FIXME: use or remove fields
struct Image {
    id: String,
    original_url: String,
    original_src: String,
    content_type: String,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct ImageFound {
    id: String,
    src: String,
    url: Url,
}

#[derive(Debug, Clone)]
struct ProcessorOutput {
    bookmark_id: String,
    url: String,
    domain: String,
    title: String,
    text_content: String,
    images: Vec<Image>,
    html: String,
}

pub fn should_retry(task: &BookmarkTask) -> bool {
    task.retries.unwrap_or(0) < TASK_MAX_RETRIES
}

pub async fn run(
    pool: &PgPool,
    config: &Config,
    mut new_task_rx: tokio::sync::watch::Receiver<()>,
    new_bookmark_tx: tokio::sync::watch::Sender<()>,
) -> Result<()> {
    let http: HttpClient = HttpClient::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("Failed to build HTTP client for bookmark ingestion")?;
    let chrome_connection = match &config.chrome {
        Some(chrome_params) => ChromeConnection::Remote {
            host: chrome_params.chrome_host.clone(),
            port: chrome_params.chrome_port,
        },
        None => ChromeConnection::Local,
    };

    let chrome_client = Arc::new(ChromeClient::new(chrome_connection));
    let mut interval = tokio::time::interval(DAEMON_IDLE_SLEEP);
    loop {
        // Process all available tasks continuously
        let mut any_processed = false;
        loop {
            match execute_step(pool, &http, &chrome_client, config).await {
                Ok(has_tasks) => {
                    if !has_tasks {
                        // No more tasks, exit inner loop
                        break;
                    }
                    any_processed = true;
                    // Continue processing if there were tasks
                }
                Err(error) => {
                    error!(?error, "Fail to process tasks");
                    break; // Exit on error to avoid infinite loop
                }
            }
        }

        // Send signal if any tasks were processed
        if any_processed {
            if let Err(error) = new_bookmark_tx.send(()) {
                error!(?error, "Fail to send signal on new bookmark");
            }
        }

        // Wait for notification or timeout when no tasks remain
        tokio::select! {
            _ = new_task_rx.changed() => {
                info!("Notification received, checking for tasks...");
                // Reset interval to avoid immediate timeout after notification
                interval.reset();
            }
            _ = interval.tick() => {
                info!("{DAEMON_IDLE_SLEEP:?} passed, checking for tasks...");
            }
        }
    }
}

async fn execute_step(
    pool: &PgPool,
    http: &HttpClient,
    chrome_client: &Arc<ChromeClient>,
    config: &Config,
) -> Result<bool> {
    let tasks: Vec<BookmarkTask> = db::bookmark_task::peek(pool, Utc::now()).await?;
    if tasks.is_empty() {
        info!("No new task");
        return Ok(false);
    }
    info!("New tasks found: {}", tasks.len());
    for task in tasks {
        info!(?task, "Executing task");
        match handle_task(pool, http, chrome_client, config, &task).await {
            Ok(_) => {
                db::bookmark_task::update(pool, task.clone(), BookmarkTaskStatus::Done, None, None)
                    .await?;
                info!(task_uuid = format!("{}", task.task_id), "Task executed")
            }
            Err(error) => {
                if should_retry(&task) {
                    let retry_value: i16 = task.retries.unwrap_or(0) + 1;
                    db::bookmark_task::update(
                        pool,
                        task.clone(),
                        BookmarkTaskStatus::Pending,
                        Some(retry_value),
                        None,
                    )
                    .await?;
                    warn!(?task, ?error, "Task failed, retying",)
                } else {
                    db::bookmark_task::update(
                        pool,
                        task.clone(),
                        BookmarkTaskStatus::Fail,
                        None,
                        Some(format!("{error}")),
                    )
                    .await?;
                    error!(?task, ?error, "Task failed");
                }
            }
        }
    }
    Ok(true)
}

async fn handle_task(
    pool: &PgPool,
    http: &HttpClient,
    chrome_client: &Arc<ChromeClient>,
    config: &Config,
    task: &BookmarkTask,
) -> Result<()> {
    if db::bookmark::get_by_canonical_url_and_user_id(pool, &task.url, task.user_id)
        .await?
        .is_some()
    {
        info!(?task, "Duplicated bookmark");
        return Ok(());
    }

    info!("Processing new bookmark for url={}", &task.url);
    let output = process_url(http, chrome_client, &task.user_id, &task.url)
        .await
        .with_context(|| format!("process_url: {}", task.url))?;

    let bookmark = Bookmark {
        bookmark_id: output.bookmark_id,
        user_id: task.user_id,
        url: output.url,
        domain: output.domain,
        title: output.title,
        tags: task.tags.to_owned(),
        summary: None,
        created_at: Utc::now(),
        updated_at: None,
    };

    // The files go first: a retry after a failed write must not find the
    // bookmark row and take it for a duplicate.
    save_static_content(
        config,
        &bookmark,
        &output.images,
        &output.html,
        &task.user_id,
    )
    .await
    .with_context(|| format!("save_static_content: bookmark_id={}", bookmark.bookmark_id))?;

    let bookmark_saved = match db::bookmark::save(pool, &bookmark, &output.text_content).await {
        Ok(bookmark_saved) => bookmark_saved,
        Err(crate::error::Error::ConstraintViolation { constraint, .. })
            if constraint == "duplicate_bookmark" =>
        {
            info!(url = %bookmark.url, user_id = %bookmark.user_id, "Duplicated bookmark");
            return Ok(());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "save_bookmark_into_database: bookmark_id={}",
                    bookmark.bookmark_id
                )
            });
        }
    };

    info!(
        url = task.url,
        bookmark_id = bookmark_saved.bookmark_id.to_string(),
        "Bookmark created",
    );
    Ok(())
}

async fn save_static_content(
    config: &Config,
    bookmark: &Bookmark,
    images: &[Image],
    content: &str,
    user_id: &Uuid,
) -> Result<()> {
    info!(
        bookmark_id = %bookmark.bookmark_id,
        user_id = %user_id,
        images_count = %images.len(),
        html_size = %content.len(),
        "Saving static content"
    );

    let bookmark_dir = config
        .data_dir
        .join(user_id.to_string())
        .join(&bookmark.bookmark_id);

    if !bookmark_dir.exists() {
        debug!(bookmark_dir = ?bookmark_dir, "Creating bookmark directory");
        tokio::fs::create_dir_all(&bookmark_dir).await?;
    }

    // Compress HTML content using gzip
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(content.as_bytes())?;
    let compressed_content = encoder.finish()?;

    let original_size = content.len();
    let compressed_size = compressed_content.len();

    let index = bookmark_dir.join("index.html.gz");
    tokio::fs::write(&index, compressed_content).await?;

    let reduction_pct = (compressed_size * 100)
        .checked_div(original_size)
        .map(|n| 100 - n)
        .unwrap_or(0);

    tracing::info!(
        "Compressed HTML from {} bytes to {} bytes ({}% reduction)",
        original_size,
        compressed_size,
        reduction_pct
    );

    let mut saved_images = 0;
    let mut skipped_images = 0;
    for image in images.iter() {
        let image_path = bookmark_dir.join(&image.id);
        if image_path.exists() {
            debug!(image_path = ?image_path, "Image already exists, skipping");
            skipped_images += 1;
            continue;
        }
        tokio::fs::write(&image_path, &image.bytes).await?;
        debug!(
            image_path = ?image_path,
            size_bytes = %image.bytes.len(),
            "Image saved"
        );
        saved_images += 1;
    }

    info!(
        bookmark_id = %bookmark.bookmark_id,
        saved_images = %saved_images,
        skipped_images = %skipped_images,
        "Static content saved successfully"
    );
    Ok(())
}

async fn process_url(
    http: &Client,
    chrome_client: &Arc<ChromeClient>,
    user_id: &Uuid,
    original_url_str: &str,
) -> Result<ProcessorOutput> {
    info!(
        url = %original_url_str,
        user_id = %user_id,
        "Starting URL processing"
    );
    let original_url = canonicalize_url(Url::parse(original_url_str)?)?;
    debug!(url = %original_url, "URL canonicalized");

    let bookmark_id: String = make_bookmark_id(&original_url)?;
    debug!(bookmark_id = %bookmark_id, "Generated bookmark_id");

    debug!(url = %original_url, "Fetching HTML content using Chrome");
    let raw_html = fetch_html_content(chrome_client, &original_url).await?;
    info!(url = %original_url, size_bytes = %raw_html.len(), "HTML content fetched from Chrome");

    debug!("Processing content with readability");
    let readability_response = readability::process(raw_html).await?;
    info!(
        title = %readability_response.title,
        text_length = %readability_response.text_content.len(),
        "Content processed"
    );

    let images_found = find_images(&original_url, &readability_response.content)?;
    info!(image_count = %images_found.len(), "Found images to process");

    let processed_images = join_all(
        images_found
            .iter()
            .map(|image_found| process_image_found(http, image_found)),
    )
    .await;

    debug!(
        processed_count = %processed_images.len(),
        "Finished processing image downloads"
    );

    let (images_ok, images_err): (Vec<_>, Vec<_>) =
        processed_images.into_iter().partition(|e| e.is_ok());

    info!(
        success_count = %images_ok.len(),
        failure_count = %images_err.len(),
        "Image processing completed"
    );

    images_err.into_iter().for_each(|error| {
        warn!("Images with error, they will be ignored, error={:?}", error);
    });

    let images_index: HashMap<String, Image> = images_ok
        .into_iter()
        .flat_map(|result| result.ok())
        .map(|image| (image.original_src.clone(), image))
        .collect();

    let (rewrite_html, images) = rewrite_images(
        &bookmark_id,
        user_id,
        &readability_response.content,
        images_index,
    )
    .await?;

    Ok(ProcessorOutput {
        bookmark_id,
        url: original_url.to_string(),
        domain: domain_from_url(&original_url)?,
        title: readability_response.title,
        text_content: readability_response.text_content,
        images,
        html: rewrite_html,
    })
}

async fn rewrite_images(
    bookmark_id: &str,
    user_id: &Uuid,
    content: &str,
    images_found: HashMap<String, Image>,
) -> Result<(String, Vec<Image>)> {
    let new_content = rewrite_str(
        content,
        RewriteStrSettings::new().append_element_content_handler(element!("img[src]", |el| {
            let img_src = el.get_attribute("src").expect("img[src] was required");
            let new_src = match &images_found.get(&img_src) {
                Some(image_found) => {
                    let src = format!(
                        "/static/{user_id}/{bookmark_id}/{image_found_id}",
                        image_found_id = image_found.id
                    );
                    info!("Rewriting image from={img_src}, to={src}");
                    src
                }
                None => {
                    warn!("Something weird happened, processed image not found, img_src={img_src}");
                    img_src
                }
            };
            el.set_attribute("src", &new_src)?;
            Ok(())
        })),
    )?;

    let images: Vec<Image> = images_found.into_values().collect();
    Ok((new_content, images))
}

async fn process_image_found(http: &Client, image_found: &ImageFound) -> Result<Image> {
    let start = std::time::Instant::now();
    debug!(url = %image_found.url, "Downloading image");

    let response = http
        .get(image_found.url.to_string())
        .send()
        .await?
        .error_for_status()?;

    let content_type = response
        .headers()
        .get("Content-Type")
        .map(|v| v.to_str().unwrap_or("application/octet-stream"))
        .unwrap_or("application/octet-stream")
        .to_string();

    let bytes = response.bytes().await?.to_vec();
    let elapsed = start.elapsed();

    info!(
        elapsed = ?elapsed,
        url = %image_found.url,
        size_bytes = %bytes.len(),
        content_type = %content_type,
        "Image downloaded"
    );

    Ok(Image {
        id: image_found.id.clone(),
        original_url: image_found.url.to_string(),
        original_src: image_found.src.to_string(),
        content_type,
        bytes,
    })
}

fn find_images(base_url: &Url, content: &str) -> Result<Vec<ImageFound>> {
    let mut images_found: Vec<ImageFound> = Vec::new();

    let _ = rewrite_str(
        content,
        RewriteStrSettings::new().append_element_content_handler(element!("img[src]", |el| {
            let img_src = el.get_attribute("src").expect("img[src] was required");
            let parsed_img_src = match Url::parse(&img_src) {
                Ok(parsed) => Ok(parsed),
                Err(url::ParseError::RelativeUrlWithoutBase) => {
                    info!("Found relative URL, img_src={img_src}");
                    base_url.join(&img_src)
                }
                Err(error) => Err(error),
            };
            match parsed_img_src {
                Ok(parsed) => {
                    let image_id: String = make_bookmark_id(&parsed)?;
                    info!("Image found, original_url={parsed}");
                    images_found.push(ImageFound {
                        id: image_id,
                        url: parsed,
                        src: img_src,
                    });
                }
                Err(error) => {
                    warn!(
                        img_src = img_src,
                        "Fail to parse URL from img_src, skipping this image, error={error}"
                    );
                }
            };
            Ok(())
        })),
    )?;

    Ok(images_found)
}

async fn fetch_html_content(chrome_client: &Arc<ChromeClient>, url: &Url) -> Result<String> {
    let start = std::time::Instant::now();
    let content = chrome_client
        .fetch_rendered_html(url)
        .await
        .with_context(|| format!("Failed to fetch HTML from Chrome for URL: {}", url))?;
    let elapsed = start.elapsed();
    info!(
        elapsed = ?elapsed,
        size_bytes = %content.len(),
        url = %url,
        "HTML fetched via Chrome"
    );
    Ok(content)
}
