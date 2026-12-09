// SPDX-License-Identifier: GPL-3.0-only

//! Profile photos from the organization's directory (Google Workspace),
//! read with Google's People API: the faces Gmail shows for colleagues,
//! which their address-book cards do not carry. Needs the
//! `directory.readonly` scope and the People API turned on in the
//! project.

use crate::error::{Error, Result};

const LIST: &str = "https://people.googleapis.com/v1/people:listDirectoryPeople";
/// People asked for at once (the most the API gives).
const PAGE: usize = 1000;
/// Pages read at most: a very large organization is cut short.
const MAX_PAGES: usize = 20;

/// Someone in the directory with a photo of their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// Lower-case addresses.
    pub emails: Vec<String>,
    pub photo_url: String,
}

/// The people in the directory who have a photo of their own (Google's
/// generated letter pictures are left out).
pub async fn people_with_photos(token: &str) -> Result<Vec<Person>> {
    let http = crate::http::client().ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
    let mut people = Vec::new();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let page_size = PAGE.to_string();
        let mut params = vec![
            ("readMask", "emailAddresses,photos"),
            ("sources", "DIRECTORY_SOURCE_TYPE_DOMAIN_PROFILE"),
            ("pageSize", page_size.as_str()),
        ];
        if let Some(t) = &page_token {
            params.push(("pageToken", t));
        }
        let url = url::Url::parse_with_params(LIST, &params)
            .map_err(|e| Error::Web(format!("directory: {e}")))?;
        let request = http.get(url).bearer_auth(token);
        let response = request
            .send()
            .await
            .map_err(|e| Error::Web(format!("directory: {e}")))?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|e| Error::Web(format!("directory: {e}")))?;
        if !status.is_success() {
            // 403: signed in before the directory was asked for, or the
            // organization's admin does not share it.
            return Err(Error::Web(format!("the directory answered {status}")));
        }
        let (found, next) = parse_page(&body)?;
        people.extend(found);
        match next {
            Some(next) => page_token = Some(next),
            None => break,
        }
    }
    Ok(people)
}

/// One page of `people:listDirectoryPeople`: its people with a photo, and
/// the next page's token.
fn parse_page(body: &[u8]) -> Result<(Vec<Person>, Option<String>)> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page {
        #[serde(default)]
        people: Vec<Entry>,
        next_page_token: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        #[serde(default)]
        email_addresses: Vec<Value>,
        #[serde(default)]
        photos: Vec<Photo>,
    }
    #[derive(serde::Deserialize)]
    struct Value {
        value: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Photo {
        url: Option<String>,
        #[serde(default)]
        default: bool,
    }
    let page: Page = serde_json::from_slice(body)
        .map_err(|e| Error::Web(format!("unexpected directory answer: {e}")))?;
    let people = page
        .people
        .into_iter()
        .filter_map(|p| {
            let photo_url = p
                .photos
                .into_iter()
                .find(|ph| !ph.default)
                .and_then(|ph| ph.url)
                .filter(|u| u.starts_with("https://"))?;
            let emails: Vec<String> = p
                .email_addresses
                .into_iter()
                .filter_map(|e| e.value)
                .map(|e| e.trim().to_lowercase())
                .filter(|e| e.contains('@'))
                .collect();
            (!emails.is_empty()).then_some(Person { emails, photo_url })
        })
        .collect();
    Ok((people, page.next_page_token.filter(|t| !t.is_empty())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_with_their_own_photo_only() {
        let body = br#"{
          "people": [
            {"emailAddresses": [{"value": "Ada@Example.org"}, {"value": "ada@alias.example.org"}],
             "photos": [{"url": "https://lh3.googleusercontent.com/a/ada=s100", "metadata": {"primary": true}}]},
            {"emailAddresses": [{"value": "bob@example.org"}],
             "photos": [{"url": "https://lh3.googleusercontent.com/a/B=s100", "default": true}]},
            {"emailAddresses": [{"value": "carol@example.org"}]},
            {"photos": [{"url": "https://lh3.googleusercontent.com/a/nobody"}]}
          ],
          "nextPageToken": "page-2"
        }"#;
        let (people, next) = parse_page(body).unwrap();
        assert_eq!(
            people,
            [Person {
                emails: vec!["ada@example.org".into(), "ada@alias.example.org".into()],
                photo_url: "https://lh3.googleusercontent.com/a/ada=s100".into(),
            }]
        );
        assert_eq!(next.as_deref(), Some("page-2"));
        let (people, next) = parse_page(b"{}").unwrap();
        assert!(people.is_empty() && next.is_none());
    }
}
