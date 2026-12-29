//! Pure-Rust Hugging Face model downloader and local model registry.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{Client, StatusCode};
use thiserror::Error;
use tokio::io::AsyncWriteExt;

use crate::domain::ModelId;

/// Default Hugging Face Hub base URL used by [`download_hf_model`].
const HF_BASE_URL: &str = "https://huggingface.co";

/// Request timeout covering full streaming downloads of large (~500 MB) model weights.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// TCP/TLS connect timeout when initiating a model download.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Required files that constitute a complete local `ModernBERT` sequence-classification model.
pub const MODEL_FILES: &[&str] = &["config.json", "tokenizer.json", "model.safetensors"];

/// Metadata describing a subdirectory discovered under `<data_dir>/models/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModel {
    /// Directory name (e.g. `MoritzLaurer--ModernBERT-base-zeroshot-v2.0`).
    pub dir_name: String,
    /// Full path to the model directory.
    pub path: PathBuf,
    /// Sum of sizes (in bytes) of regular files currently inside `path`.
    pub total_bytes: u64,
    /// `true` iff every file in [`MODEL_FILES`] is present as a regular file.
    pub is_complete: bool,
}

/// Error returned when enumerating installed models fails.
#[derive(Debug, Error)]
#[error("failed to read models directory '{}': {source}", path.display())]
pub struct ListModelsError {
    /// Directory path whose read failed.
    pub path: PathBuf,
    /// Underlying filesystem error.
    #[source]
    pub source: std::io::Error,
}

/// Error returned when downloading a model from Hugging Face (or a custom mirror base URL) fails.
#[derive(Debug, Error)]
pub enum DownloadModelError {
    /// Failed to construct the streaming `reqwest` HTTP client.
    #[error("failed to build download HTTP client: {source}")]
    Client {
        /// Underlying `reqwest` error.
        #[source]
        source: reqwest::Error,
    },
    /// Failed to create the target model directory or write/rename a downloaded file.
    #[error("filesystem error for '{}': {source}", path.display())]
    Io {
        /// File or directory path involved.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// HTTP transport or timeout error while requesting or streaming a model file.
    #[error("HTTP download failed for '{url}': {source}")]
    Request {
        /// URL being downloaded.
        url: String,
        /// Underlying `reqwest` error.
        #[source]
        source: reqwest::Error,
    },
    /// Server returned a non-2xx HTTP status code for a required model file.
    #[error("HTTP {status} downloading '{url}'")]
    HttpStatus {
        /// HTTP status code returned by the server.
        status: StatusCode,
        /// URL that returned the error status.
        url: String,
    },
}

/// Returns the local directory path for `model` beneath `data_dir`.
#[must_use]
pub fn model_dir_for(data_dir: &Path, model: &ModelId) -> PathBuf {
    data_dir.join("models").join(model.dir_slug())
}

/// Returns `true` iff all required [`MODEL_FILES`] exist as regular files inside `model_dir`.
#[must_use]
pub fn is_model_installed(model_dir: &Path) -> bool {
    MODEL_FILES
        .iter()
        .all(|file| model_dir.join(file).is_file())
}

/// Lists all model subdirectories found under `<data_dir>/models/` sorted by directory name.
///
/// Returns an empty list if `<data_dir>/models/` does not exist yet.
///
/// # Errors
/// Returns [`ListModelsError`] if the models directory or an entry inside it cannot be read.
pub fn list_installed_models(data_dir: &Path) -> Result<Vec<InstalledModel>, ListModelsError> {
    let models_root = data_dir.join("models");
    if !models_root.exists() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(&models_root).map_err(|source| ListModelsError {
        path: models_root.clone(),
        source,
    })?;

    let mut models = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ListModelsError {
            path: models_root.clone(),
            source,
        })?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let total_bytes = sum_dir_file_bytes(&path)?;
        let is_complete = is_model_installed(&path);
        models.push(InstalledModel {
            dir_name,
            path,
            total_bytes,
            is_complete,
        });
    }

    models.sort_by(|a, b| a.dir_name.cmp(&b.dir_name));
    Ok(models)
}

fn sum_dir_file_bytes(dir: &Path) -> Result<u64, ListModelsError> {
    let entries = fs::read_dir(dir).map_err(|source| ListModelsError {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut total = 0_u64;
    for entry in entries {
        let entry = entry.map_err(|source| ListModelsError {
            path: dir.to_path_buf(),
            source,
        })?;
        let metadata = entry.metadata().map_err(|source| ListModelsError {
            path: entry.path(),
            source,
        })?;
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

/// Downloads all [`MODEL_FILES`] for `model` from Hugging Face Hub into `<data_dir>/models/<slug>/`.
///
/// Files are streamed directly to disk via `<file>.part` and atomically renamed upon completion
/// so large weights are never buffered in memory and interrupted downloads leave no corrupt files.
///
/// # Errors
/// Returns [`DownloadModelError`] if HTTP client setup, networking, status validation, or disk I/O fails.
pub async fn download_hf_model(
    data_dir: &Path,
    model: &ModelId,
) -> Result<PathBuf, DownloadModelError> {
    download_model_from_base(HF_BASE_URL, data_dir, model).await
}

/// Downloads all [`MODEL_FILES`] for `model` from `base_url` into `<data_dir>/models/<slug>/`.
///
/// URLs follow Hugging Face's layout: `<base_url>/<org>/<name>/resolve/main/<file>`.
///
/// # Errors
/// Returns [`DownloadModelError`] if HTTP client setup, networking, status validation, or disk I/O fails.
pub async fn download_model_from_base(
    base_url: &str,
    data_dir: &Path,
    model: &ModelId,
) -> Result<PathBuf, DownloadModelError> {
    let client = Client::builder()
        .user_agent("ferss/0.1")
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|source| DownloadModelError::Client { source })?;

    let target_dir = model_dir_for(data_dir, model);
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|source| DownloadModelError::Io {
            path: target_dir.clone(),
            source,
        })?;

    let trimmed_base = base_url.trim_end_matches('/');
    for file in MODEL_FILES {
        let url = format!("{trimmed_base}/{}/resolve/main/{file}", model.as_str());
        let final_path = target_dir.join(file);
        let part_path = target_dir.join(format!("{file}.part"));
        stream_file_atomically(&client, &url, &part_path, &final_path).await?;
    }

    Ok(target_dir)
}

async fn stream_file_atomically(
    client: &Client,
    url: &str,
    part_path: &Path,
    final_path: &Path,
) -> Result<(), DownloadModelError> {
    let mut response =
        client
            .get(url)
            .send()
            .await
            .map_err(|source| DownloadModelError::Request {
                url: url.to_owned(),
                source,
            })?;

    let status = response.status();
    if !status.is_success() {
        return Err(DownloadModelError::HttpStatus {
            status,
            url: url.to_owned(),
        });
    }

    let mut file =
        tokio::fs::File::create(part_path)
            .await
            .map_err(|source| DownloadModelError::Io {
                path: part_path.to_path_buf(),
                source,
            })?;

    let write_result: Result<(), DownloadModelError> = async {
        while let Some(chunk) =
            response
                .chunk()
                .await
                .map_err(|source| DownloadModelError::Request {
                    url: url.to_owned(),
                    source,
                })?
        {
            file.write_all(&chunk)
                .await
                .map_err(|source| DownloadModelError::Io {
                    path: part_path.to_path_buf(),
                    source,
                })?;
        }
        file.flush()
            .await
            .map_err(|source| DownloadModelError::Io {
                path: part_path.to_path_buf(),
                source,
            })?;
        Ok(())
    }
    .await;

    if let Err(err) = write_result {
        drop(file);
        // Best-effort cleanup so the primary download error is preserved.
        drop(tokio::fs::remove_file(part_path).await);
        return Err(err);
    }

    drop(file);
    if let Err(source) = tokio::fs::rename(part_path, final_path).await {
        // Best-effort cleanup so the primary rename error is preserved.
        drop(tokio::fs::remove_file(part_path).await);
        return Err(DownloadModelError::Io {
            path: final_path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_mock_hf_server(
        routes: HashMap<String, &'static [u8]>,
    ) -> Result<(String, tokio::task::JoinHandle<()>), std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let routes = Arc::new(routes);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut req_buf = [0_u8; 4096];
                    let Ok(n) = stream.read(&mut req_buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default();
                    let response = routes.get(path).map_or_else(
                        || {
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found".to_vec()
                        },
                        |body| {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let mut out = Vec::with_capacity(header.len() + body.len());
                            out.extend_from_slice(header.as_bytes());
                            out.extend_from_slice(body);
                            out
                        },
                    );
                    drop(stream.write_all(&response).await);
                });
            }
        });
        Ok((format!("http://{addr}"), handle))
    }

    #[tokio::test]
    async fn downloads_model_atomically_and_reports_registry_metadata()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model = ModelId::parse("test-org/tiny-modernbert")?;

        assert_eq!(list_installed_models(temp.path())?, Vec::new());
        let expected_dir = model_dir_for(temp.path(), &model);
        assert!(!is_model_installed(&expected_dir));

        let config_bytes: &[u8] = br#"{"vocab_size":64}"#;
        let tokenizer_bytes: &[u8] = br#"{"version":"1.0"}"#;
        let weights_bytes: &[u8] = b"FAKE_SAFETENSORS_PAYLOAD_0123456789";

        let routes = HashMap::from([
            (
                "/test-org/tiny-modernbert/resolve/main/config.json".to_owned(),
                config_bytes,
            ),
            (
                "/test-org/tiny-modernbert/resolve/main/tokenizer.json".to_owned(),
                tokenizer_bytes,
            ),
            (
                "/test-org/tiny-modernbert/resolve/main/model.safetensors".to_owned(),
                weights_bytes,
            ),
        ]);
        let (base_url, server) = spawn_mock_hf_server(routes).await?;

        let downloaded_dir = download_model_from_base(&base_url, temp.path(), &model).await?;
        assert_eq!(downloaded_dir, expected_dir);
        assert!(is_model_installed(&downloaded_dir));
        for file in MODEL_FILES {
            assert!(!downloaded_dir.join(format!("{file}.part")).exists());
        }

        let listed = list_installed_models(temp.path())?;
        assert_eq!(listed.len(), 1);
        let expected_bytes =
            (config_bytes.len() + tokenizer_bytes.len() + weights_bytes.len()) as u64;
        assert_eq!(listed[0].dir_name, "test-org--tiny-modernbert");
        assert_eq!(listed[0].path, expected_dir);
        assert_eq!(listed[0].total_bytes, expected_bytes);
        assert!(listed[0].is_complete);

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn download_fails_on_non_2xx_without_marking_model_complete()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let model = ModelId::parse("test-org/missing-model")?;
        let routes = HashMap::from([(
            "/test-org/missing-model/resolve/main/config.json".to_owned(),
            b"{}".as_slice(),
        )]);
        let (base_url, server) = spawn_mock_hf_server(routes).await?;

        let err = download_model_from_base(&base_url, temp.path(), &model)
            .await
            .err()
            .ok_or("expected HTTP 404 download failure")?;
        assert!(matches!(
            err,
            DownloadModelError::HttpStatus {
                status: StatusCode::NOT_FOUND,
                ..
            }
        ));
        assert!(!is_model_installed(&model_dir_for(temp.path(), &model)));

        let listed = list_installed_models(temp.path())?;
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].is_complete);

        server.abort();
        Ok(())
    }
}
