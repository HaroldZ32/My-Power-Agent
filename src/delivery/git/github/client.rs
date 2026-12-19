//! Credentials belong to one configured repository. Request data never
//! selects a host, credential path, proxy or HTTP transport option.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{Client, Response, StatusCode};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;
use tokio::time::timeout;

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Account {
    repository: String,
    id: u64,
    token: String,
    test_port: Option<u16>,
}

const CREDENTIAL: &str = "github_credential_unavailable";
const UNAVAILABLE: &str = "github_unavailable";
const INVALID: &str = "github_evidence_mismatch";

fn account(state: &Path, name: &str) -> Result<Account> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state.join("credentials.github.json"))
        .map_err(|_| CREDENTIAL)?;
    let m = f.metadata().map_err(|_| CREDENTIAL)?;
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    if !m.is_file()
        || m.nlink() != 1
        || m.mode() & 0o7777 != 0o600
        || m.uid() != unsafe { libc::geteuid() }
        || m.len() > 65536
    {
        return Err(CREDENTIAL.into());
    }
    let mut bytes = Vec::new();
    f.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| CREDENTIAL)?;
    let records: Vec<Account> = serde_json::from_slice(&bytes).map_err(|_| CREDENTIAL)?;
    let mut matches = records.into_iter().filter(|entry| entry.repository == name);
    let found = matches.next().ok_or(CREDENTIAL)?;
    if matches.next().is_some()
        || found.id == 0
        || found.token.is_empty()
        || found.token.len() > 4096
        || !found
            .token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        || (found.test_port.is_some() != (found.token == "mpa-loopback-fixture"))
        || found.test_port == Some(0)
    {
        return Err(CREDENTIAL.into());
    }
    Ok(found)
}

pub(in crate::delivery::git) struct Remote {
    auth: Account,
    api: String,
    url: String,
    client: Client,
    pub id: String,
    pub dest: Destination,
}

async fn body(mut response: Response) -> Result<Value> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if data.len() + chunk.len() > 8 * 1024 * 1024 {
            return Err(INVALID.into());
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID.into())
}

impl Remote {
    pub async fn open(o: &Value, state: &Path) -> Result<Self> {
        let dest = Destination::parse(o)?;
        let auth = account(state, &dest.repository)?;
        let (api, web, host) = if let Some(port) = auth.test_port {
            // Loopback fixtures accept one well-known dummy value only.
            let local = format!("http://127.0.0.1:{port}");
            (local.clone(), local.clone(), local)
        } else {
            (
                "https://api.github.com".into(),
                "https://github.com".into(),
                "github.com".into(),
            )
        };
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .user_agent("mpa-delivery")
            .build()
            .map_err(|_| UNAVAILABLE)?;
        let remote = Self {
            api: format!("{api}/repos/{}", dest.repository),
            url: format!("{web}/{}.git", dest.repository),
            id: format!("{host}/{}", auth.id),
            client,
            dest,
            auth,
        };
        for binding in [
            &o["baseline"],
            &o["authorization"]["plan"],
            &o["pushed"],
            &o["external"],
        ] {
            if binding["repository_id"]
                .as_str()
                .is_some_and(|id| id != remote.id)
                || binding["identity"]
                    .as_str()
                    .is_some_and(|id| id != remote.id)
            {
                return Err("git_repository_changed".into());
            }
        }
        remote.identify().await?;
        Ok(remote)
    }
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.api))
            .header("X-GitHub-Api-Version", "2026-03-10")
            .header("Accept", "application/vnd.github+json")
            .bearer_auth(&self.auth.token)
    }
    async fn read(&self, path: &str, query: &[(&str, &str)], allow_absent: bool) -> Result<Value> {
        let response = self
            .request(reqwest::Method::GET, path)
            .query(query)
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        match response.status() {
            StatusCode::OK => body(response).await,
            StatusCode::NOT_FOUND if allow_absent => Ok(Value::Null),
            _ => Err(UNAVAILABLE.into()),
        }
    }
    fn matches_repo(&self, repo: &Value) -> bool {
        repo["id"] == self.auth.id && repo["full_name"] == self.dest.repository
    }
    pub fn recheck_credential(&self, state: &Path) -> Result<()> {
        if account(state, &self.dest.repository)? != self.auth {
            return Err(CREDENTIAL.into());
        }
        Ok(())
    }
    pub async fn identify(&self) -> Result<()> {
        if !self.matches_repo(&self.read("", &[], false).await?) {
            return Err("git_repository_changed".into());
        }
        Ok(())
    }
    pub async fn tip(&self, reference: &str) -> Result<Option<String>> {
        let path = format!(
            "/git/ref/{}",
            reference.strip_prefix("refs/").ok_or(INVALID)?
        );
        let r = self.read(&path, &[], true).await?;
        if r.is_null() {
            return Ok(None);
        }
        if r["ref"] != reference || r["object"]["type"] != "commit" {
            return Err(INVALID.into());
        }
        let id = r["object"]["sha"]
            .as_str()
            .filter(|v| tree::is_hex(v, 40))
            .ok_or(INVALID)?;
        Ok(Some(id.into()))
    }
    pub async fn base(&self, expected: &str) -> Result<()> {
        let tip = self
            .tip(&self.dest.base_ref)
            .await?
            .ok_or("git_base_missing")?;
        if tip != expected {
            return Err(Error::Drift(tip));
        }
        Ok(())
    }
    pub async fn absent(&self) -> Result<()> {
        if self.tip(&self.dest.target_ref).await?.is_some() {
            return Err("git_target_exists".into());
        }
        Ok(())
    }

    // Only invoked on a new private mirror with no user Git configuration.
    // Pass the HTTP header in the Git process environment, never in argv.
    pub async fn transport(
        &self,
        mirror: &Mirror,
        args: &[&str],
        refs: &[&str],
    ) -> Result<std::process::Output> {
        let authorization = STANDARD.encode(format!("x-access-token:{}", self.auth.token));
        let mut command = mirror.repo.command(&[
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.proxy=",
            "-c",
            "transfer.fsckObjects=true",
            "--config-env=http.extraHeader=MPA_GIT_HEADER",
        ]);
        command
            .env(
                "GIT_ALLOW_PROTOCOL",
                if self.auth.test_port.is_some() {
                    "http"
                } else {
                    "https"
                },
            )
            .env(
                "MPA_GIT_HEADER",
                format!("Authorization: Basic {authorization}"),
            )
            .args(args)
            .arg(&self.url)
            .args(refs);
        timeout(Duration::from_secs(180), command.output())
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE.into())
    }

    pub async fn branch(&self, o: &Value, plan: &Value) -> Result<()> {
        let id = plan["commit"]
            .as_str()
            .filter(|v| tree::is_hex(v, 40))
            .ok_or(INVALID)?;
        if plan["repository_id"] != self.id
            || plan["destination"] != o["destination"]
            || plan["base_commit"] != o["baseline"]["commit"]
            || plan["digest"] != o["source"]["root"]
            || plan["operation_id"] != o["operation_id"]
            || plan["target_ref"] != self.dest.target_ref
        {
            return Err(INVALID.into());
        }
        let commit = self.read(&format!("/git/commits/{id}"), &[], false).await?;
        if commit["sha"] != id
            || commit["tree"]["sha"] != plan["tree"]
            || commit["parents"].as_array().map(Vec::len) != Some(1)
            || commit["parents"][0]["sha"] != plan["base_commit"]
            || commit["message"].as_str().map(str::trim_end)
                != Some(candidate::message(o)?.as_str())
            || self.tip(&self.dest.target_ref).await?.as_deref() != Some(id)
        {
            return Err("github_branch_unconfirmed".into());
        }
        Ok(())
    }
    fn proof(&self, o: &Value, pr: &Value, plan: &Value) -> Option<Value> {
        let number = pr["number"].as_u64().filter(|n| *n > 0)?;
        let url = format!("https://github.com/{}/pull/{number}", self.dest.repository);
        let expected = &plan["pull_request"];
        if pr["html_url"] != url
            || !matches!(pr["state"].as_str(), Some("open" | "closed"))
            || !self.matches_repo(&pr["head"]["repo"])
            || !self.matches_repo(&pr["base"]["repo"])
            || pr["head"]["sha"] != plan["commit"]
            || pr["base"]["sha"] != plan["base_commit"]
            || pr["head"]["ref"] != expected["head"]
            || pr["base"]["ref"] != expected["base"]
            || pr["title"] != expected["title"]
            || pr["body"] != expected["body"]
        {
            return None;
        }
        Some(
            json!({"operation_id":o["pr_operation_id"],"number":number,"url":url,
            "repository_id":self.id,"commit":plan["commit"],"base_commit":plan["base_commit"]}),
        )
    }
    pub async fn search(&self, o: &Value, plan: &Value) -> Result<Option<Value>> {
        let owner = self.dest.repository.split_once('/').ok_or(INVALID)?.0;
        let head = format!(
            "{}:{}",
            owner,
            plan["pull_request"]["head"].as_str().ok_or(INVALID)?
        );
        let base = plan["pull_request"]["base"].as_str().ok_or(INVALID)?;
        let data = self
            .read(
                "/pulls",
                &[
                    ("head", &head),
                    ("base", base),
                    ("state", "all"),
                    ("per_page", "100"),
                ],
                false,
            )
            .await?;
        let rows = data.as_array().ok_or(INVALID)?;
        if rows.len() >= 100 {
            return Err("github_pr_search_incomplete".into());
        }
        let mut exact = None;
        for pr in rows {
            if let Some(proof) = self.proof(o, pr, plan) {
                if exact.replace(proof).is_some() {
                    return Err("github_pr_ambiguous".into());
                }
            } else if pr["state"] != "closed" || pr["body"] == plan["pull_request"]["body"] {
                return Err("github_pr_mismatch".into());
            }
        }
        Ok(exact)
    }
    pub async fn create(&self, o: &Value, plan: &Value) -> std::result::Result<Value, Report> {
        let response = self
            .request(reqwest::Method::POST, "/pulls")
            .json(&plan["pull_request"])
            .send()
            .await;
        if let Ok(r) = response {
            match r.status().as_u16() {
                201 => {
                    if let Ok(pr) = body(r).await {
                        if let Some(proof) = self.proof(o, &pr, plan) {
                            return Ok(proof);
                        }
                    }
                }
                400 | 401 | 403 | 404 | 409 | 422 | 429 => {
                    return Err(Report::Failed("github_pr_rejected".into()))
                }
                _ => {}
            }
        }
        self.search(o, plan)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| Report::Unknown("github_pr_unconfirmed".into()))
    }
}
