//! Forgejo's REST-only operations. All requests use the configured API root.
use super::{CHECK, Github, ReviewComment, Target, Thread};
use crate::{Result, fetch};
use mithrandiff_core::scheduler::Platform;
use reqwest::{Client, Method};
use serde::Deserialize;
use serde_json::{Value, json};

impl Github {
    pub fn forgejo(client: Client, api: &str, token: Option<String>) -> Result<Self> {
        let token = token
            .filter(|t| !t.trim().is_empty())
            .ok_or("Forgejo requires MITHRANDIFF_GIT_TOKEN")?;
        let mut forge = Self::new(client, api, None, None, Some(token))?;
        if !forge.base.ends_with("/api/v1") {
            return Err("Forgejo API URL must end in /api/v1");
        }
        forge.platform = Platform::Forgejo;
        Ok(forge)
    }

    pub fn is_forgejo(&self) -> bool {
        self.platform == Platform::Forgejo
    }

    pub fn authorization(&self, token: &str) -> String {
        if self.is_forgejo() {
            format!("token {token}")
        } else {
            format!("Bearer {token}")
        }
    }

    pub fn viewer(&self) -> Option<&str> {
        self.slug.get().map(String::as_str)
    }

    pub async fn forgejo_login(&self) -> Result<&str> {
        let name = self
            .slug
            .get_or_try_init(|| async {
                let bytes = self
                    .get("user", &self.token(None).await?, "application/json")
                    .await?;
                let user: Value =
                    serde_json::from_slice(&bytes).map_err(|_| "invalid Forgejo user")?;
                user["login"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .ok_or("missing Forgejo login")
            })
            .await?;
        Ok(name)
    }

    pub fn pull_url(&self, repo: &str, number: u64) -> String {
        if self.is_forgejo() {
            let base = self.base.trim_end_matches("/api/v1");
            format!("{base}/{repo}/pulls/{number}")
        } else {
            format!("https://github.com/{repo}/pull/{number}")
        }
    }

    // Follow page numbers, never send a token to a URL from a Link header.
    pub async fn forgejo_list(&self, path: &str, token: &str) -> Result<Vec<Value>> {
        let mut items = vec![];
        for page in 1..=1000 {
            let url = format!("{}/{path}?limit=50&page={page}", self.base);
            let response = self
                .client
                .get(url)
                .header("Authorization", self.authorization(token))
                .send()
                .await
                .map_err(|_| "Forgejo list request failed")?;
            let more = response
                .headers()
                .get("link")
                .and_then(|h| h.to_str().ok())
                .is_some_and(|s| s.contains("rel=\"next\""));
            let batch: Vec<Value> = fetch::json(response).await?;
            let last = batch.is_empty() || (!more && batch.len() < 50);
            items.extend(batch);
            if last {
                return Ok(items);
            }
        }
        Err("too many Forgejo pages")
    }
}

#[derive(Deserialize)]
pub(super) struct Status {
    pub context: String,
    pub status: String,
    #[serde(default)]
    pub description: String,
}

impl Target<'_> {
    // The combined status returns the latest result for each context.
    pub(super) async fn forgejo_statuses(&self) -> Result<Vec<Status>> {
        #[derive(Deserialize)]
        struct Combined {
            statuses: Vec<Status>,
        }
        let path = format!("commits/{}/status?limit=50", self.sha);
        let response = self
            .request(Method::GET, &path)
            .send()
            .await
            .map_err(|_| "Forgejo status lookup failed")?;
        Ok(fetch::json::<Combined>(response).await?.statuses)
    }

    pub(super) async fn status(&self, state: &str, description: &str) -> Result<u64> {
        let url = self.github.pull_url(&self.pr.repo, self.pr.number.get());
        self.request(Method::POST, &format!("statuses/{}", self.sha))
            .json(
                &json!({"state":state,"context":CHECK,"description":description,"target_url":url}),
            )
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| "Forgejo status unconfirmed")?;
        // There is no check ID. Completion posts to the same SHA and context.
        Ok(0)
    }

    async fn list(&self, path: &str) -> Result<Vec<Value>> {
        self.github
            .forgejo_list(&format!("repos/{}/{path}", self.pr.repo), self.token)
            .await
    }

    pub async fn post_issue(&self, body: &str) -> Option<u16> {
        self.request(Method::POST, &format!("issues/{}/comments", self.pr.number))
            .json(&json!({"body":body}))
            .send()
            .await
            .ok()
            .map(|r| r.status().as_u16())
    }

    pub(super) async fn forgejo_own_comment(
        &self,
        markers: &[&str],
    ) -> Result<Option<(u64, String)>> {
        let viewer = self.github.forgejo_login().await?;
        for c in self
            .list(&format!("issues/{}/comments", self.pr.number))
            .await?
        {
            if c["user"]["login"] == viewer
                && let Some(body) = c["body"].as_str()
                && markers.iter().any(|m| body.contains(m))
            {
                let id = c["id"].as_u64().ok_or("invalid Forgejo comment")?;
                return Ok(Some((id, body.to_owned())));
            }
        }
        Ok(None)
    }

    pub async fn forgejo_label(&self, name: &str, add: bool) -> Result<()> {
        let labels = self.list("labels").await?;
        let id = if let Some(label) = labels.iter().find(|l| l["name"] == name) {
            label["id"].as_u64()
        } else if add {
            let response = self
                .request(Method::POST, "labels")
                .json(&json!({"name":name,"color":"#fbca04"}))
                .send()
                .await
                .map_err(|_| "Forgejo label creation unconfirmed")?;
            fetch::json::<Value>(response).await?["id"].as_u64()
        } else {
            return Ok(());
        }
        .ok_or("missing Forgejo label ID")?;
        if add {
            self.issue(Method::POST, "labels", &json!({"labels":[id]}))
                .await
        } else {
            self.issue(Method::DELETE, &format!("labels/{id}"), &json!({}))
                .await
        }
    }

    pub(super) async fn forgejo_comments(&self) -> Result<Vec<ReviewComment>> {
        let path = format!("pulls/{}/reviews", self.pr.number);
        let mut comments = vec![];
        for review in self.list(&path).await? {
            if review["comments_count"] == 0 {
                continue;
            }
            let id = review["id"].as_u64().ok_or("missing Forgejo review ID")?;
            let response = self
                .request(Method::GET, &format!("{path}/{id}/comments"))
                .send()
                .await
                .map_err(|_| "Forgejo review lookup failed")?;
            // GitHub also returns position, but there it is a diff offset.
            #[derive(Deserialize)]
            struct Inline {
                position: Option<i64>,
                #[serde(flatten)]
                comment: ReviewComment,
            }
            let batch: Vec<Inline> = fetch::json(response).await?;
            for Inline {
                position,
                mut comment,
            } in batch
            {
                comment.line = position.and_then(|n| n.try_into().ok());
                comments.push(comment);
            }
        }
        Ok(comments)
    }

    pub(super) async fn forgejo_threads(&self) -> Result<Vec<Thread>> {
        let viewer = self.github.forgejo_login().await?;
        Ok(self
            .forgejo_comments()
            .await?
            .into_iter()
            .filter(|c| c.user.as_ref().is_some_and(|u| u.login == viewer))
            .map(|c| Thread {
                path: c.path,
                line: c.line.unwrap_or_default(),
                body: c.body,
                resolved: c.resolver.is_some(),
                ..Thread::default()
            })
            .collect())
    }
}
