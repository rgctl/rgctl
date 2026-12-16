use super::*;

#[test]
fn data_files_must_not_be_stored() {
    // The defect: these have fixed URLs for every repository, so a cached copy is another repo's numbers.
    for path in [
        "/",
        "/metagraph.json",
        "/communities.json",
        "/manifest.json",
        "/graph_payload.bin",
        "/metanode_members.bin",
        "/taint/shard.json",
        "/architecture",
    ] {
        assert_eq!(
            cache_control_for(path, StatusCode::OK),
            CACHE_CONTROL_NO_STORE,
            "{path}"
        );
    }
}

#[test]
fn content_hashed_assets_stay_cacheable_on_success_and_not_modified() {
    // `assets/index.v2-8LyXOaho.js` means one thing forever, so a year is correct and makes reloads cheap.
    for path in ["/assets/index.v2-8LyXOaho.js", "/assets/index-C5raQVw-.css"] {
        for status in [StatusCode::OK, StatusCode::NOT_MODIFIED] {
            assert_eq!(
                cache_control_for(path, status),
                CACHE_CONTROL_IMMUTABLE,
                "{path} ({status}) should be immutable-cacheable"
            );
        }
    }
}

#[test]
fn error_responses_under_assets_are_never_immutable() {
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        assert_eq!(
            cache_control_for("/assets/does-not-exist.js", status),
            CACHE_CONTROL_NO_STORE,
            "error status {status} under /assets/ must not be immutable"
        );
    }
}

#[test]
fn the_header_lands_on_the_response_and_strips_last_modified_for_no_store() {
    let mut response = Response::new(Body::empty());
    response.headers_mut().insert(
        header::LAST_MODIFIED,
        axum::http::HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
    );
    let stamped = with_cache_policy(response, "/metagraph.json");
    assert_eq!(
        stamped
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some(CACHE_CONTROL_NO_STORE)
    );
    assert!(
        stamped.headers().get(header::LAST_MODIFIED).is_none(),
        "no-store responses must drop Last-Modified"
    );

    let mut asset_ok = Response::new(Body::empty());
    asset_ok.headers_mut().insert(
        header::LAST_MODIFIED,
        axum::http::HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
    );
    let stamped_asset = with_cache_policy(asset_ok, "/assets/index-abc123.js");
    assert_eq!(
        stamped_asset
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some(CACHE_CONTROL_IMMUTABLE)
    );
    assert!(stamped_asset.headers().get(header::LAST_MODIFIED).is_some());

    let asset_404 = (StatusCode::NOT_FOUND, Body::empty()).into_response();
    let stamped_404 = with_cache_policy(asset_404, "/assets/does-not-exist.js");
    assert_eq!(
        stamped_404
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some(CACHE_CONTROL_NO_STORE)
    );
}
