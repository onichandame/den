//! Deterministic protocol checks for the exact hf-hub version den uses.

use hf_hub::{api::sync::ApiBuilder, Cache, Repo, RepoType};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[test]
fn pinned_resume_and_offline_lookup_work() {
    let temporary = tempfile::tempdir().unwrap();
    let content = b"the complete model weights used by a deterministic protocol test";
    let digest = format!("{:x}", Sha256::digest(content));
    let revision = "a".repeat(40);
    let repo = Repo::with_revision("test/model".to_owned(), RepoType::Model, revision.clone());
    let blobs = temporary.path().join("models--test--model/blobs");
    fs::create_dir_all(&blobs).unwrap();
    fs::write(blobs.join(format!("{digest}.part")), &content[..17]).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let expected_revision = revision.clone();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut count = 0;
        while count < 2 && Instant::now() < deadline {
            let (mut socket, _) = match listener.accept() {
                Ok(value) => value,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut raw = Vec::new();
            while !raw.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                raw.push(byte[0]);
            }
            let request = String::from_utf8(raw).unwrap();
            assert!(request.starts_with(&format!(
                "GET /test/model/resolve/{expected_revision}/model.onnx "
            )));
            let lower = request.to_ascii_lowercase();
            let (start, end) = if count == 0 {
                assert!(lower.contains("range: bytes=0-0"));
                (0, 0)
            } else {
                assert!(lower.contains("range: bytes=17-"));
                (17, content.len() - 1)
            };
            observed.lock().unwrap().push(request);
            let body = &content[start..=end];
            write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nx-repo-commit: {expected_revision}\r\netag: \"{digest}\"\r\nConnection: close\r\n\r\n", body.len(), content.len()).unwrap();
            socket.write_all(body).unwrap();
            count += 1;
        }
        assert_eq!(count, 2, "download did not perform expected requests");
    });
    let api = ApiBuilder::from_cache(Cache::new(temporary.path().to_path_buf()))
        .with_token(None)
        .with_endpoint(endpoint)
        .with_progress(false)
        .with_retries(0)
        .build()
        .unwrap();
    let downloaded = api.repo(repo.clone()).get("model.onnx");
    server.join().unwrap();
    let downloaded = downloaded.unwrap();
    assert_eq!(fs::read(&downloaded).unwrap(), content);
    assert!(downloaded.to_str().unwrap().contains(&revision));
    // The mock server is now gone. A pinned local read must not need it.
    assert_eq!(
        api.repo(repo.clone()).get("model.onnx").unwrap(),
        downloaded
    );
    assert_eq!(
        Cache::new(temporary.path().to_path_buf())
            .repo(repo)
            .get("model.onnx"),
        Some(downloaded)
    );
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
#[ignore = "requires live Hugging Face network access"]
fn live_hf_current_commit_and_small_file_download() {
    let directory = tempfile::tempdir().unwrap();
    let api = ApiBuilder::from_cache(Cache::new(directory.path().to_path_buf()))
        .with_token(None)
        .with_endpoint("https://huggingface.co".to_owned())
        .with_progress(false)
        .with_retries(2)
        .build()
        .unwrap();
    let info = api.model(den::models::BEKKO.to_owned()).info().unwrap();
    assert_eq!(info.sha.len(), 40);
    let repo = Repo::with_revision(
        den::models::BEKKO.to_owned(),
        RepoType::Model,
        info.sha.clone(),
    );
    let path = api.repo(repo.clone()).get("1_Pooling/config.json").unwrap();
    let config: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(config["word_embedding_dimension"], 384);
    assert_eq!(config["pooling_mode_mean_tokens"], true);
    assert_eq!(api.repo(repo).get("1_Pooling/config.json").unwrap(), path);
    eprintln!("live HF fixed revision {} download verified", info.sha);
}
