use gloo_net::http::Request;
use gloo_net::Error;
use shared::TagsWithCounters;

pub async fn get_all_tags(token: &String) -> Result<TagsWithCounters, Error> {
    const ENDPOINT: &str = "/api/v1/tags";
    let response = Request::get(ENDPOINT)
        .header("Authorization", &format!("Bearer {token}"))
        .send()
        .await?
        .json::<TagsWithCounters>()
        .await?;
    log::info!("Api get all tags");
    Ok(response)
}
