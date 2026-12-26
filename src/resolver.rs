use crate::types::{Candidate, ResolveResult, ResolveStatus};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

/// Normalizes title string by stripping punctuation and redundant whitespace
pub fn normalize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Checks if two author / publisher names match or have significant overlap
pub fn authors_match(author_a: &str, author_b: &str) -> bool {
    let a = author_a.trim().to_lowercase();
    let b = author_b.trim().to_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }

    let clean_a: String = a
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    let clean_b: String = b
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();

    let clean_a_trim = clean_a.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean_b_trim = clean_b.split_whitespace().collect::<Vec<_>>().join(" ");

    if clean_a_trim.is_empty() || clean_b_trim.is_empty() {
        return false;
    }

    if clean_a_trim == clean_b_trim {
        return true;
    }

    let stop_words: HashSet<&str> = [
        "the",
        "a",
        "an",
        "and",
        "&",
        "inc",
        "llc",
        "ltd",
        "corp",
        "corporation",
        "media",
        "studios",
        "studio",
        "productions",
        "production",
        "network",
        "podcast",
        "podcasts",
        "group",
        "radio",
    ]
    .iter()
    .copied()
    .collect();

    let words_a: HashSet<&str> = clean_a_trim
        .split_whitespace()
        .filter(|w| !stop_words.contains(w))
        .collect();
    let words_b: HashSet<&str> = clean_b_trim
        .split_whitespace()
        .filter(|w| !stop_words.contains(w))
        .collect();

    !words_a.is_empty()
        && !words_b.is_empty()
        && (words_a.is_subset(&words_b) || words_b.is_subset(&words_a))
}

fn resolve_redirect_url(base_url: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_string());
    }
    let (scheme, rest) = base_url.split_once("://")?;
    if loc.starts_with("//") {
        return Some(format!("{}:{}", scheme, loc));
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if loc.starts_with('/') {
        return Some(format!("{}://{}{}", scheme, authority, loc));
    }
    let path_and_query = &rest[authority.len()..];
    let path_only = path_and_query.split(['?', '#']).next().unwrap_or("");
    let dir = match path_only.rfind('/') {
        Some(idx) => &path_only[..=idx],
        None => "/",
    };
    Some(format!("{}://{}{}{}", scheme, authority, dir, loc))
}

/// Inspects a podcast RSS feed URL over HTTP:
/// Follows HTTP 301/308 redirects (saving only permanent moves) and <itunes:new-feed-url>.
pub fn verify_feed_status(feed_url: &str) -> (String, bool, Option<String>) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();

    let re_new_feed =
        Regex::new(r"(?i)<itunes:new-feed-url>\s*(https?://[^\s<]+)\s*</itunes:new-feed-url>")
            .unwrap();
    let mut current_url = feed_url.to_string();
    let mut permanent_url = feed_url.to_string();
    let mut all_permanent = true;

    for _hop in 0..=5 {
        match agent.get(&current_url).call() {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if matches!(status, 301 | 302 | 303 | 307 | 308) {
                    let Some(next_url) = resp
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|loc| resolve_redirect_url(&current_url, loc))
                    else {
                        let moved =
                            permanent_url.trim_end_matches('/') != feed_url.trim_end_matches('/');
                        return (permanent_url, moved, Some(format!("HTTP {}", status)));
                    };
                    // A permanent hop after a temporary one says nothing about the address we have.
                    all_permanent &= matches!(status, 301 | 308);
                    if all_permanent {
                        permanent_url = next_url.clone();
                    }
                    current_url = next_url;
                    continue;
                }

                let perm_moved =
                    permanent_url.trim_end_matches('/') != feed_url.trim_end_matches('/');
                if !(200..300).contains(&status) {
                    return (permanent_url, perm_moved, Some(format!("HTTP {}", status)));
                }

                // Read up to 8KB of body to check for itunes:new-feed-url
                let mut reader = std::io::Read::take(resp.into_body().into_reader(), 8192);
                let mut buf = Vec::new();
                let _ = std::io::Read::read_to_end(&mut reader, &mut buf);
                let snippet = String::from_utf8_lossy(&buf);

                let new_feed = re_new_feed
                    .captures(&snippet)
                    .map(|c| c[1].trim().to_string());

                let effective_url = new_feed.unwrap_or(permanent_url);
                let moved = effective_url.trim_end_matches('/') != feed_url.trim_end_matches('/');
                return (effective_url, moved, None);
            }
            Err(e) => {
                let perm_moved =
                    permanent_url.trim_end_matches('/') != feed_url.trim_end_matches('/');
                return (permanent_url, perm_moved, Some(e.to_string()));
            }
        }
    }

    let perm_moved = permanent_url.trim_end_matches('/') != feed_url.trim_end_matches('/');
    (
        permanent_url,
        perm_moved,
        Some("Too many redirects".to_string()),
    )
}

/// Queries Apple Podcasts Search API to resolve a show title and publisher.
pub fn search_apple_podcasts(
    title: &str,
    author: Option<&str>,
    verify_feed: bool,
) -> ResolveResult {
    let encoded_term = utf8_percent_encode(title, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "https://itunes.apple.com/search?media=podcast&entity=podcast&term={}&limit=8",
        encoded_term
    );

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent("iTunes/12.11.3 (Windows; Microsoft Windows 10 x64)")
        .build()
        .into();

    let mut response_val: Option<Value> = None;
    for attempt in 0..3 {
        match agent.get(&url).call() {
            Ok(resp) => {
                if let Ok(val) = resp.into_body().read_json::<Value>() {
                    response_val = Some(val);
                    break;
                }
            }
            Err(ureq::Error::StatusCode(code)) if code == 429 || code == 403 || code == 503 => {
                std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }

    let payload = match response_val {
        Some(p) => p,
        None => {
            return ResolveResult {
                status: ResolveStatus::NotFound,
                original_title: title.to_string(),
                original_author: author.map(ToString::to_string),
                feed_url: None,
                matched_title: None,
                artist: None,
                artwork_url: None,
                candidates: Vec::new(),
                reason: "Directory query timed out or returned no response".to_string(),
                was_moved: false,
            };
        }
    };

    let empty_vec = Vec::new();
    let raw_results = payload
        .get("results")
        .and_then(|r| r.as_array())
        .unwrap_or(&empty_vec);

    let mut valid_candidates = Vec::new();
    for res in raw_results {
        if let Some(feed) = res.get("feedUrl").and_then(|f| f.as_str()) {
            let col_name = res
                .get("collectionName")
                .and_then(|c| c.as_str())
                .unwrap_or(title);
            let artist_name = res.get("artistName").and_then(|a| a.as_str()).unwrap_or("");
            let artwork = res
                .get("artworkUrl100")
                .and_then(|a| a.as_str())
                .map(ToString::to_string);

            valid_candidates.push(Candidate {
                collection_name: col_name.to_string(),
                artist_name: artist_name.to_string(),
                feed_url: feed.to_string(),
                artwork_url: artwork,
            });
        }
    }

    if valid_candidates.is_empty() {
        return ResolveResult {
            status: ResolveStatus::NotFound,
            original_title: title.to_string(),
            original_author: author.map(ToString::to_string),
            feed_url: None,
            matched_title: None,
            artist: None,
            artwork_url: None,
            candidates: Vec::new(),
            reason: "No active RSS feed found in directory".to_string(),
            was_moved: false,
        };
    }

    let norm_target = normalize_title(title);
    let target_lower = title.trim().to_lowercase();

    let mut exact_matches = Vec::new();
    let mut close_matches = Vec::new();

    for cand in &valid_candidates {
        let cand_lower = cand.collection_name.trim().to_lowercase();
        let cand_norm = normalize_title(&cand.collection_name);

        if cand_lower == target_lower || (!norm_target.is_empty() && cand_norm == norm_target) {
            exact_matches.push(cand.clone());
        } else if !target_lower.is_empty()
            && !cand_lower.is_empty()
            && (cand_lower.starts_with(&format!("{}:", target_lower))
                || cand_lower.starts_with(&format!("{} -", target_lower))
                || target_lower.starts_with(&format!("{}:", cand_lower))
                || target_lower.starts_with(&format!("{} -", cand_lower)))
        {
            close_matches.push(cand.clone());
        }
    }

    // 1. Single exact title match
    if exact_matches.len() == 1 {
        let chosen = exact_matches.remove(0);
        let mut final_feed = chosen.feed_url;
        let mut was_moved = false;

        if verify_feed {
            let (eff_url, moved, _) = verify_feed_status(&final_feed);
            if moved {
                final_feed = eff_url;
                was_moved = true;
            }
        }

        return ResolveResult {
            status: ResolveStatus::Resolved,
            original_title: title.to_string(),
            original_author: author.map(ToString::to_string),
            feed_url: Some(final_feed),
            matched_title: Some(chosen.collection_name),
            artist: Some(chosen.artist_name),
            artwork_url: chosen.artwork_url,
            candidates: Vec::new(),
            reason: "Exact title match".to_string(),
            was_moved,
        };
    }

    // 2. Multiple exact title matches (Same-name collision)
    if exact_matches.len() > 1 {
        if let Some(target_author) = author {
            let author_matches: Vec<Candidate> = exact_matches
                .iter()
                .filter(|c| authors_match(target_author, &c.artist_name))
                .cloned()
                .collect();

            if author_matches.len() == 1 {
                let chosen = author_matches.into_iter().next().unwrap();
                let mut final_feed = chosen.feed_url;
                let mut was_moved = false;

                if verify_feed {
                    let (eff_url, moved, _) = verify_feed_status(&final_feed);
                    if moved {
                        final_feed = eff_url;
                        was_moved = true;
                    }
                }

                return ResolveResult {
                    status: ResolveStatus::Resolved,
                    original_title: title.to_string(),
                    original_author: author.map(ToString::to_string),
                    feed_url: Some(final_feed),
                    matched_title: Some(chosen.collection_name),
                    artist: Some(chosen.artist_name),
                    artwork_url: chosen.artwork_url,
                    candidates: exact_matches,
                    reason: "Disambiguated duplicate title using publisher metadata".to_string(),
                    was_moved,
                };
            }
        }

        // Multiple matches remain ambiguous
        return ResolveResult {
            status: ResolveStatus::Ambiguous,
            original_title: title.to_string(),
            original_author: author.map(ToString::to_string),
            feed_url: None,
            matched_title: None,
            artist: None,
            artwork_url: None,
            candidates: exact_matches,
            reason: "Multiple shows found with this exact title (requires selection)".to_string(),
            was_moved: false,
        };
    }

    // 3. No exact matches, evaluate close subtitle matches
    if !close_matches.is_empty() {
        if let Some(target_author) = author {
            let close_author_matches: Vec<Candidate> = close_matches
                .iter()
                .filter(|c| authors_match(target_author, &c.artist_name))
                .cloned()
                .collect();

            if close_author_matches.len() == 1 {
                let chosen = close_author_matches.into_iter().next().unwrap();
                return ResolveResult {
                    status: ResolveStatus::Resolved,
                    original_title: title.to_string(),
                    original_author: author.map(ToString::to_string),
                    feed_url: Some(chosen.feed_url),
                    matched_title: Some(chosen.collection_name),
                    artist: Some(chosen.artist_name),
                    artwork_url: chosen.artwork_url,
                    candidates: close_matches,
                    reason: "Matched subtitle prefix and publisher".to_string(),
                    was_moved: false,
                };
            }
        }

        return ResolveResult {
            status: ResolveStatus::Ambiguous,
            original_title: title.to_string(),
            original_author: author.map(ToString::to_string),
            feed_url: None,
            matched_title: None,
            artist: None,
            artwork_url: None,
            candidates: close_matches,
            reason: "Near-match candidates found in directory".to_string(),
            was_moved: false,
        };
    }

    // 4. No matching podcast found (Do NOT blindly fall back to unrelated results)
    ResolveResult {
        status: ResolveStatus::NotFound,
        original_title: title.to_string(),
        original_author: author.map(ToString::to_string),
        feed_url: None,
        matched_title: None,
        artist: None,
        artwork_url: None,
        candidates: Vec::new(),
        reason: "No matching podcast found in directory".to_string(),
        was_moved: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_authors_match_logic() {
        assert!(authors_match("The New York Times", "New York Times"));
        assert!(authors_match("Vox Media", "Vox"));
        assert!(authors_match("BBC World Service", "BBC"));
        assert!(!authors_match("BBC", "iHeartPodcasts"));
    }

    #[test]
    fn test_normalize_title_logic() {
        assert_eq!(normalize_title("The Daily & Co."), "the daily co");
        assert_eq!(normalize_title("Planet Money!"), "planet money");
    }

    #[test]
    fn punctuation_only_author_does_not_match_real_publisher() {
        assert!(!authors_match("...", "NPR"));
        assert!(!authors_match("NPR", "-"));
        assert!(!authors_match("---", "..."));
        assert!(!authors_match("A", "NPR Radiolab"));
    }

    #[test]
    fn verify_feed_status_distinguishes_temporary_and_permanent_redirects() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = thread::spawn(move || {
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 1024];
                let n = stream.read(&mut req).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req[..n]);
                let resp = if req_str.starts_with("GET /temp ") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{}/target.xml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        addr
                    )
                } else if req_str.starts_with("GET /mixed ") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{}/perm\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        addr
                    )
                } else if req_str.starts_with("GET /perm ") {
                    format!(
                        "HTTP/1.1 301 Moved Permanently\r\nLocation: http://{}/target.xml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        addr
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<rss></rss>\n".to_string()
                };
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let temp_url = format!("http://{}/temp", addr);
        let (eff_temp, moved_temp, err_temp) = verify_feed_status(&temp_url);
        assert!(err_temp.is_none());
        assert!(!moved_temp);
        assert_eq!(eff_temp, temp_url);

        let perm_url = format!("http://{}/perm", addr);
        let (eff_perm, moved_perm, err_perm) = verify_feed_status(&perm_url);
        assert!(err_perm.is_none());
        assert!(moved_perm);
        assert_eq!(eff_perm, format!("http://{}/target.xml", addr));

        let mixed_url = format!("http://{}/mixed", addr);
        assert_eq!(verify_feed_status(&mixed_url), (mixed_url, false, None));

        handle.join().unwrap();
    }

    #[test]
    fn verify_feed_status_reads_past_first_chunk() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let part1 = "<rss version=\"2.0\"><channel><title>Moved</title>\n";
            let part2 = "<itunes:new-feed-url>https://new.example.com/rss</itunes:new-feed-url></channel></rss>\n";
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                part1.len() + part2.len(),
                part1
            );
            stream.write_all(headers.as_bytes()).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(25));
            stream.write_all(part2.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let feed_url = format!("http://{}/feed.xml", addr);
        let (effective_url, moved, err) = verify_feed_status(&feed_url);
        handle.join().unwrap();

        assert!(err.is_none(), "unexpected error: {:?}", err);
        assert!(
            moved,
            "expected moved feed, got unchanged {}",
            effective_url
        );
        assert_eq!(effective_url, "https://new.example.com/rss");
    }
}
