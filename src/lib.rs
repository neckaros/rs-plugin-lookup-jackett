use std::collections::HashMap;

use error::JackettError;
use extism_pdk::{http, log, plugin_fn, FnResult, HttpRequest, Json, LogLevel, WithReturnCode};
#[cfg(target_arch = "wasm32")]
use extism_pdk::info;

use rs_plugin_common_interfaces::{lookup::{RsLookupQuery, RsLookupSourceResult, RsLookupWrapper}, request::{RsRequest, RsRequestPluginRequest, RsRequestStatus}, CredentialType, CustomParam, CustomParamTypes, PluginInformation, PluginType};
use rs_torrent_magnet::magnet_from_torrent;
use serde::{Deserialize, Serialize};

use urlencoding::encode;
use unidecode::unidecode;

mod episode_filter;
pub mod error;

use episode_filter::{title_matches_episode, title_matches_season};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "PascalCase")] 
pub struct JackettResults {
    pub results: Vec<JackettResult>,
}

impl JackettResults {
    pub fn censor(&mut self, token: &str) {
        for result in &mut self.results {
            if let Some(link) = &mut result.link {
                result.link = Some(link.replace(token, ""));
            }
        }
    }
}

const JACKET_MIME: &str = "jackett/torrent";
const DEFAULT_BASE_URL: &str = "http://127.0.0.1:9117";

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "PascalCase")] 
pub struct JackettResult {
    pub title: String,
    pub tracker: Option<String>,
    pub link: Option<String>,
    pub magnet_uri: Option<String>,
    pub size: Option<u64>,
    pub seeders: u64,
}

impl TryFrom<JackettResult> for RsRequest {
    type Error = JackettError;
    
    fn try_from(value: JackettResult) -> Result<Self, JackettError> {
        let mut request = if let Some(magnet) = value.magnet_uri {
            RsRequest { upload_id: None, url: magnet, mime: Some("applications/x-bittorrent".to_owned()), size: value.size, filename: Some(value.title), referer: value.tracker, status: RsRequestStatus::Unprocessed, permanent: true, ..Default::default() }
        } else if let Some(url) = value.link {
            // Some indexers give the magnet as the link: a magnet is permanent. Otherwise a link
            // carrying the indexer's token, to a torrent file: process turns it into a magnet
            let magnet = url.starts_with("magnet:");
            let mime = if magnet { "applications/x-bittorrent" } else { JACKET_MIME };
            RsRequest { upload_id: None, url, mime: Some(mime.to_owned()), size: value.size, filename: Some(value.title), referer: value.tracker, status: RsRequestStatus::Unprocessed, permanent: magnet, ..Default::default() }
        } else {
            return Err(JackettError::NoLink(value))
        };
        request.parse_filename();
        Ok(request)
    }
}

/// The version Redseat shows for the plugin: the minor of the crate version
/// (0.N.0 is version N), so a release can't report an older number.
const PLUGIN_VERSION: u16 = parse_version(env!("CARGO_PKG_VERSION_MINOR"));

const fn parse_version(digits: &str) -> u16 {
    let bytes = digits.as_bytes();
    let mut value = 0u16;
    let mut i = 0;
    while i < bytes.len() {
        value = value * 10 + (bytes[i] - b'0') as u16;
        i += 1;
    }
    value
}

#[plugin_fn]
pub fn infos() -> FnResult<Json<PluginInformation>> {
    Ok(Json(
        PluginInformation {
            name: "jackett_lookup".into(),
            capabilities: vec![PluginType::Lookup, PluginType::Request],
            version: PLUGIN_VERSION,
            interface_version: 1,
            publisher: "neckaros".into(),
            repo: Some("https://github.com/neckaros/rs-plugin-lookup-jackett".to_string()),
            description: "fetch possible movies or episode with the Jackett API".into(),
            credential_kind: Some(CredentialType::Token),
            settings: vec![
                CustomParam {
                    name: "base_url".into(),
                    param: CustomParamTypes::Url(Some(DEFAULT_BASE_URL.into())),
                    description: Some("Jackett server base URL".into()),
                    required: false,
                }
            ],
            ..Default::default()
        }
    ))
}


pub fn get_request(base_url: Option<&str>, token: String, params: HashMap<&str, String>) -> HttpRequest {
    let base_url = base_url.unwrap_or(DEFAULT_BASE_URL);
    let url = format!("{}/api/v2.0/indexers/all/results", base_url.trim_end_matches('/'));

    let params_string = params.into_iter().map(|(key, value)| format!("{}={}", key, encode(&value))).collect::<Vec<_>>().join("&");
    #[cfg(target_arch = "wasm32")]
    info!("{}?apikey={}&{}", url, token, params_string);
    HttpRequest {
        url: format!("{}?apikey={}&{}", url, token, params_string),
        headers: Default::default(),
        method: Some("GET".into()),
    }
}

#[plugin_fn]
pub fn lookup(Json(lookup): Json<RsLookupWrapper>) -> FnResult<Json<RsLookupSourceResult>> {
    if let Some(token) = lookup.credential.and_then(|l| l.password) {
        let base_url = lookup.params
            .as_ref()
            .and_then(|p| p.get("base_url"))
            .and_then(|s| match s {
                CustomParamTypes::Url(v) | CustomParamTypes::Text(v) => v.as_deref(),
                _ => None,
            });

        if let RsLookupQuery::Episode(episode_query) = lookup.query {
            let mut params = HashMap::from([
                ("t", "tvsearch".to_owned()),
                ("Season", episode_query.season.to_string()),
            ]);
            if let Some(imdb) = episode_query.ids.as_ref().and_then(|ids| ids.imdb()) {
                params.insert("imdbid", imdb.to_owned());
            } else if let Some(name) = episode_query.name.as_ref() {
                params.insert("Query", unidecode(name));
            } else {
                return Err(WithReturnCode::new(extism_pdk::Error::msg("Not supported"), 404));
            }
            if let Some(number) = episode_query.number {
                params.insert("Ep", number.to_string());
            }

            let request = get_request(base_url, token.clone(), params);

            let res = http::request::<()>(&request, None);
            match res {
                Ok(res) if res.status_code() >= 200 && res.status_code() < 300 => {
                    match res.json::<JackettResults>() {
                        Ok(r) => {
                            let mut results = r.results;
                            results.retain(|result| match episode_query.number {
                                Some(number) => title_matches_episode(
                                    &result.title,
                                    episode_query.season,
                                    number,
                                ),
                                None => title_matches_season(
                                    &result.title,
                                    episode_query.season,
                                ),
                            });
                            results.sort_by(|a, b| b.seeders.cmp(&a.seeders));
                            let requests: Vec<RsRequest> = results.into_iter().filter_map(|t| RsRequest::try_from(t).ok()).map(|mut r| {
                                r.url = r.url.replace(&token, "#token#");
                                r
                            } ).collect();
                            Ok(Json(RsLookupSourceResult::Requests(requests)))
                        }
                        Err(e) => {
                            log!(LogLevel::Error, "JSON parse error for episode lookup: {}", e);
                            Err(WithReturnCode::new(e, 500))
                        }
                    }
                }
                Ok(res) => {
                    log!(LogLevel::Error, "HTTP error ({}) {}: {}", request.url.replace(&token, "#token#"), res.status_code(), String::from_utf8_lossy(&res.body()));
                    Err(WithReturnCode::new(extism_pdk::Error::msg(format!("HTTP error: {}", res.status_code())), res.status_code() as i32))
                }
                Err(e) => {
                    log!(LogLevel::Error, "HTTP request failed for episode lookup: {}", e);
                    Err(WithReturnCode(e, 500))
                }
            }
        } else if let RsLookupQuery::Movie(movie_query) = lookup.query {
            let mut params = HashMap::from([("t", "movie".to_owned())]);
            if let Some(imdb) = movie_query.ids.as_ref().and_then(|ids| ids.imdb()) {
                params.insert("imdbid", imdb.to_owned());
            } else if let Some(name) = movie_query.name.as_ref() {
                params.insert("Query", unidecode(name));
            } else {
                return Err(WithReturnCode::new(extism_pdk::Error::msg("Not supported"), 404));
            }

            let request = get_request(base_url, token.clone(), params);

            let res = http::request::<()>(&request, None);
            match res {
                Ok(res) if res.status_code() >= 200 && res.status_code() < 300 => {
                    match res.json::<JackettResults>() {
                        Ok(r) => {
                            let mut results = r.results;
                            results.sort_by(|a, b| b.seeders.cmp(&a.seeders));
                            let requests: Vec<RsRequest> = results.into_iter().filter_map(|t| RsRequest::try_from(t).ok()).map(|mut r| {
                                r.url = r.url.replace(&token, "#token#");
                                r
                            } ).collect();
                            Ok(Json(RsLookupSourceResult::Requests(requests)))
                        }
                        Err(e) => {
                            log!(LogLevel::Error, "JSON parse error for movie lookup: {}", e);
                            Err(WithReturnCode::new(e, 500))
                        }
                    }
                }
                Ok(res) => {
                    log!(LogLevel::Error, "HTTP error ({}) {}: {}", request.url.replace(&token, "#token#"), res.status_code(), String::from_utf8_lossy(&res.body()));
                    Err(WithReturnCode::new(extism_pdk::Error::msg(format!("HTTP error: {}", res.status_code())), res.status_code() as i32))
                }
                Err(e) => {
                    log!(LogLevel::Error, "HTTP request failed for movie lookup: {}", e);
                    Err(WithReturnCode(e, 500))
                }
            }
        } else {
            Ok(Json(RsLookupSourceResult::NotApplicable))
        }
        
    } else {
        Err(WithReturnCode::new(extism_pdk::Error::msg("Need token"), 401))
    }
}



#[plugin_fn]
pub fn process(Json(request): Json<RsRequestPluginRequest>) -> FnResult<Json<RsRequest>> {
    if request.request.mime == Some(JACKET_MIME.to_owned()) {
        if let Some(token) = request.credential.and_then(|l| l.password) {
            let httprequest = HttpRequest {
                url: request.request.url.replace("#token#", token.as_str()),
                headers: Default::default(),
                method: Some("GET".into()),
            };
            let res = http::request::<()>(&httprequest, None);
            match res {
                Ok(res) if res.status_code() >= 200 && res.status_code() < 300 => {
                    let encoded = res.body();
                    let magnet = magnet_from_torrent(encoded)
                        .map_err(|e| WithReturnCode::new(extism_pdk::Error::msg(format!("Failed to parse torrent: {}", e)), 500))?;
                    let mut final_request = request.request.clone();
                    final_request.url = magnet;
                    // A magnet, for the request plugins (the server runs them again on a changed link)
                    final_request.status = RsRequestStatus::Unprocessed;
                    final_request.permanent = true;
                    final_request.mime = Some("applications/x-bittorrent".to_owned());
                    Ok(Json(final_request))
                }
                Ok(res) => {
                    log!(LogLevel::Error, "HTTP error (process) ({}) {}: {}", request.request.url, res.status_code(), String::from_utf8_lossy(&res.body()));
                    Err(WithReturnCode::new(extism_pdk::Error::msg(format!("HTTP error: {}", res.status_code())), res.status_code() as i32))
                }
                Err(e) => {
                    log!(LogLevel::Error, "HTTP request failed (process) for {}: {}", request.request.url, e);
                    Err(WithReturnCode::new(extism_pdk::Error::msg("Request failed"), 500))
                }
            }
        } else {
            Err(WithReturnCode::new(extism_pdk::Error::msg("Need token"), 401))
        }
    } else {
        Err(WithReturnCode::new(extism_pdk::Error::msg("Not supported"), 404))
    }
}


#[plugin_fn]
pub fn request_permanent(Json(request): Json<RsRequestPluginRequest>) -> FnResult<Json<RsRequest>> {
    if request.request.mime == Some(JACKET_MIME.to_owned()) {
        if let Some(token) = request.credential.and_then(|l| l.password) {
            let httprequest = HttpRequest {
                url: request.request.url.replace("#token#", token.as_str()),
                headers: Default::default(),
                method: Some("GET".into()),
            };
            let res = http::request::<()>(&httprequest, None);
            match res {
                Ok(res) if res.status_code() >= 200 && res.status_code() < 300 => {
                    let encoded = res.body();
                    let magnet = magnet_from_torrent(encoded)
                        .map_err(|e| WithReturnCode::new(extism_pdk::Error::msg(format!("Failed to parse torrent: {}", e)), 500))?;
                    let mut final_request = request.request.clone();
                    final_request.url = magnet;
                    final_request.status = RsRequestStatus::Unprocessed;
                    final_request.permanent = true;
                    final_request.mime = Some("applications/x-bittorrent".to_owned());
                    Ok(Json(final_request))
                }
                Ok(res) => {
                    log!(LogLevel::Error, "HTTP error (request_permanent) ({}) {}: {}", request.request.url, res.status_code(), String::from_utf8_lossy(&res.body()));
                    Err(WithReturnCode::new(extism_pdk::Error::msg(format!("HTTP error: {}", res.status_code())), res.status_code() as i32))
                }
                Err(e) => {
                    log!(LogLevel::Error, "HTTP request failed (request_permanent) for {}: {}", request.request.url, e);
                    Err(WithReturnCode::new(extism_pdk::Error::msg("Request failed"), 500))
                }
            }
        } else {
            Err(WithReturnCode::new(extism_pdk::Error::msg("Need token"), 401))
        }
    } else {
        Err(WithReturnCode::new(extism_pdk::Error::msg("Not supported"), 404))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnets_are_permanent() {
        let result = |link: Option<&str>, magnet_uri: Option<&str>| {
            RsRequest::try_from(JackettResult {
                title: "Title".to_owned(),
                link: link.map(str::to_owned),
                magnet_uri: magnet_uri.map(str::to_owned),
                ..Default::default()
            })
            .expect("a request")
        };
        let magnet = result(Some("http://jackett.example/dl?apikey=#token#"), Some("magnet:?xt=urn:btih:abc"));
        assert!(magnet.permanent);
        assert_eq!(magnet.url, "magnet:?xt=urn:btih:abc");
        let link_magnet = result(Some("magnet:?xt=urn:btih:abc"), None);
        assert!(link_magnet.permanent);
        assert_eq!(link_magnet.mime.as_deref(), Some("applications/x-bittorrent"));
        let torrent = result(Some("http://jackett.example/dl?apikey=#token#"), None);
        assert!(!torrent.permanent);
        assert_eq!(torrent.mime.as_deref(), Some(JACKET_MIME));
        assert_eq!(torrent.status, RsRequestStatus::Unprocessed);
    }

    #[test]
    fn request() {
        let request = get_request(None, "testtoken".to_owned(), HashMap::from([("testparam1", "A".to_owned()), ("testparam2", "B".to_owned())]));

        // HashMap iteration order is not guaranteed, so we check parts instead
        assert!(request.url.starts_with("http://127.0.0.1:9117/api/v2.0/indexers/all/results?apikey=testtoken&"));
        assert!(request.url.contains("testparam1=A"));
        assert!(request.url.contains("testparam2=B"));
    }

    #[test]
    fn request_with_custom_base_url() {
        let request = get_request(Some("http://192.168.1.100:9117"), "testtoken".to_owned(), HashMap::from([("t", "tvsearch".to_owned())]));

        assert_eq!(request.url, "http://192.168.1.100:9117/api/v2.0/indexers/all/results?apikey=testtoken&t=tvsearch");
    }

    #[test]
    fn request_with_trailing_slash() {
        let request = get_request(Some("http://192.168.1.100:9117/"), "testtoken".to_owned(), HashMap::from([("t", "movie".to_owned())]));

        assert_eq!(request.url, "http://192.168.1.100:9117/api/v2.0/indexers/all/results?apikey=testtoken&t=movie");
    }

    #[test]
    fn request_with_imdbid() {
        let request = get_request(None, "testtoken".to_owned(), HashMap::from([
            ("t", "tvsearch".to_owned()),
            ("imdbid", "tt14824792".to_owned()),
            ("Season", "2".to_owned()),
            ("Ep", "7".to_owned()),
        ]));

        assert!(request.url.contains("imdbid=tt14824792"));
        assert!(request.url.contains("t=tvsearch"));
        assert!(request.url.contains("Season=2"));
        assert!(request.url.contains("Ep=7"));
    }
}
