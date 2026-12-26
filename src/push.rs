//! Wakes a phone through Firebase Cloud Messaging. The message holds no data about anyone.

use gcp_auth::{CustomServiceAccount, TokenProvider};
use serde_json::json;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

#[derive(Clone)]
pub struct Push {
    account: Arc<CustomServiceAccount>,
    client: reqwest::Client,
    url: String,
}

impl Push {
    pub fn from_file(path: &Path) -> Result<Self, Box<dyn Error>> {
        let account = CustomServiceAccount::from_file(path)?;
        let project = account
            .project_id()
            .ok_or("the service account has no project_id")?;
        let url = format!("https://fcm.googleapis.com/v1/projects/{project}/messages:send");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            account: Arc::new(account),
            client,
            url,
        })
    }

    /// Returns false when the push token will never work again. Other failures are only logged,
    /// because the phone also asks for news by itself.
    pub async fn wake(&self, push_token: &str) -> bool {
        match self.send(push_token).await {
            Ok(reqwest::StatusCode::NOT_FOUND) => false,
            Ok(status) if status.is_success() => true,
            Ok(status) => {
                tracing::warn!(%status, "push was refused");
                true
            }
            Err(error) => {
                tracing::warn!(%error, "push failed");
                true
            }
        }
    }

    async fn send(
        &self,
        push_token: &str,
    ) -> Result<reqwest::StatusCode, Box<dyn Error + Send + Sync>> {
        let access = self.account.token(&[SCOPE]).await?;
        let message = json!({
            "message": {
                "token": push_token,
                "data": { "type": "poke" },
                "android": { "priority": "HIGH", "ttl": "1800s" }
            }
        });
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(access.as_str())
            .json(&message)
            .send()
            .await?;
        Ok(response.status())
    }
}
