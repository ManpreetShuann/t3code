//! Opt-in Linux static delivery of a trusted, prebuilt renderer (no dev proxy).
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, FileType, Mode, OFlags, ResolveFlags},
};
use serde::Deserialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

const MAX_HTML: usize = 1024 * 1024;
const MAX_MANIFEST: usize = 2 * 1024 * 1024;
const MAX_ASSET: usize = 32 * 1024 * 1024;
const MAX_ASSETS: usize = 4096;
const MAX_ACTIVE_READS: usize = 4;
const MAX_WAITING_READS: usize = 12;
const READ_QUEUE_TIMEOUT: Duration = Duration::from_secs(1);
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const CONFINED: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS)
    .union(ResolveFlags::NO_XDEV);

#[derive(Clone)]
pub struct RendererDist(Arc<Dist>);

struct Dist {
    directory: OwnedFd,
    index: Vec<u8>,
    epub: Option<Vec<u8>>,
    assets: BTreeSet<String>,
    reads: Arc<Semaphore>,
    read_waiters: Semaphore,
}

impl Dist {
    async fn admit_read(&self) -> Option<OwnedSemaphorePermit> {
        match self.reads.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(TryAcquireError::Closed) => None,
            Err(TryAcquireError::NoPermits) => {
                let _waiting = self.read_waiters.try_acquire().ok()?;
                tokio::time::timeout(READ_QUEUE_TIMEOUT, self.reads.clone().acquire_owned())
                    .await
                    .ok()?
                    .ok()
            }
        }
    }
}

#[derive(Deserialize)]
struct Entry {
    file: String,
    #[serde(default)]
    css: Vec<String>,
    #[serde(default)]
    assets: Vec<String>,
}

impl RendererDist {
    /// Admit only an explicitly supplied local build that actually references
    /// a readable JavaScript entry. The runtime caller must remain loopback-only.
    pub fn open(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() || root.parent().is_none() {
            return Err(invalid());
        }
        let directory = fs::openat2(
            fs::CWD,
            root,
            DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|_| invalid())?;
        require_owned_directory(&directory)?;
        let manifest: BTreeMap<String, Entry> =
            serde_json::from_slice(&read_file(&directory, ".vite/manifest.json", MAX_MANIFEST)?)
                .map_err(|_| invalid())?;
        let index = read_html(&directory, "index.html")?;
        let entry = manifest.get("index.html").ok_or_else(invalid)?;
        let index_text = std::str::from_utf8(&index).map_err(|_| invalid())?;
        if !is_manifest_asset(&entry.file)
            || asset_type(&entry.file) != Some("text/javascript; charset=utf-8")
            || !index_mentions(index_text, &entry.file)
            || read_file(&directory, &entry.file, MAX_ASSET)?.is_empty()
        {
            return Err(invalid());
        }
        let epub = if let Some(entry) = manifest.get("epub-preview.html") {
            let html = read_html(&directory, "epub-preview.html")?;
            let text = std::str::from_utf8(&html).map_err(|_| invalid())?;
            if !is_manifest_asset(&entry.file)
                || asset_type(&entry.file) != Some("text/javascript; charset=utf-8")
                || !index_mentions(text, &entry.file)
                || read_file(&directory, &entry.file, MAX_ASSET)?.is_empty()
            {
                return Err(invalid());
            }
            Some(html)
        } else {
            None
        };

        let mut assets = BTreeSet::new();
        for part in manifest.into_values() {
            for path in std::iter::once(part.file)
                .chain(part.css)
                .chain(part.assets)
            {
                if !is_manifest_asset(&path) {
                    return Err(invalid());
                }
                if asset_type(&path).is_some() {
                    assets.insert(path);
                    if assets.len() > MAX_ASSETS {
                        return Err(invalid());
                    }
                }
            }
        }
        Ok(Self(Arc::new(Dist {
            directory,
            index,
            epub,
            assets,
            reads: Arc::new(Semaphore::new(MAX_ACTIVE_READS)),
            read_waiters: Semaphore::new(MAX_WAITING_READS),
        })))
    }

    /// Install only as the final fallback. Explicit API routes always win.
    pub fn mount_for_origin(self, router: Router, address: SocketAddr) -> Router {
        if !address.ip().is_loopback() || address.port() == 0 {
            return router;
        }
        let host: Arc<str> = Arc::from(address.to_string());
        let origin: Arc<str> = Arc::from(format!("http://{address}"));
        router.fallback(move |request| {
            let renderer = self.clone();
            let host = host.clone();
            let origin = origin.clone();
            async move { renderer.serve(request, &host, &origin).await }
        })
    }

    async fn serve(self, request: Request, expected_host: &str, expected_origin: &str) -> Response {
        let headers = request.headers();
        let mut hosts = headers.get_all(header::HOST).iter();
        let mut origins = headers.get_all(header::ORIGIN).iter();
        if hosts.next().and_then(|value| value.to_str().ok()) != Some(expected_host)
            || hosts.next().is_some()
            || origins
                .next()
                .is_some_and(|value| value.to_str().ok() != Some(expected_origin))
            || origins.next().is_some()
            || ["forwarded", "x-forwarded-host", "x-forwarded-proto"]
                .iter()
                .any(|name| headers.contains_key(*name))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        let head = request.method() == Method::HEAD;
        if !head && request.method() != Method::GET {
            return StatusCode::NOT_FOUND.into_response();
        }
        if request.uri().authority().is_some() || request.uri().scheme().is_some() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let path = request.uri().path().strip_prefix('/').unwrap_or_default();
        if path.is_empty() || path == "index.html" {
            return response(self.0.index.clone(), "text/html; charset=utf-8", head);
        }
        if !is_safe_path(path) {
            return StatusCode::NOT_FOUND.into_response();
        }
        if path == "epub-preview.html" {
            return match &self.0.epub {
                Some(html) => response(html.clone(), "text/html; charset=utf-8", head),
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
        if self.0.assets.contains(path)
            && let Some(mime) = asset_type(path)
        {
            let Some(permit) = self.0.admit_read().await else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            let path = path.to_owned();
            let operation = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                read_file(&self.0.directory, &path, MAX_ASSET)
            });
            return match operation.await {
                Ok(Ok(bytes)) => response(bytes, mime, head),
                _ => StatusCode::NOT_FOUND.into_response(),
            };
        }

        let prefix = path
            .split('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !path.contains('.')
            && !matches!(
                prefix.as_str(),
                "api" | "assets" | "callback" | "mcp" | "oauth" | "ws"
            )
            && request
                .headers()
                .get_all(header::ACCEPT)
                .iter()
                .any(|accept| {
                    accept.to_str().is_ok_and(|value| {
                        value.split(',').any(|range| {
                            let mut parts = range.split(';');
                            parts
                                .next()
                                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
                                && parts.all(|param| {
                                    !param.trim().strip_prefix("q=").is_some_and(|q| {
                                        q.trim()
                                            .parse::<f32>()
                                            .map_or(true, |quality| quality <= 0.0)
                                    })
                                })
                        })
                    })
                })
        {
            return response(self.0.index.clone(), "text/html; charset=utf-8", head);
        }
        StatusCode::NOT_FOUND.into_response()
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Prebuilt renderer bundle is unavailable or invalid.",
    )
}

fn require_owned_directory(directory: impl AsFd) -> io::Result<()> {
    let metadata = fs::fstat(directory).map_err(|_| invalid())?;
    if FileType::from_raw_mode(metadata.st_mode) != FileType::Directory
        || metadata.st_uid != rustix::process::geteuid().as_raw()
        || metadata.st_mode & 0o022 != 0
    {
        return Err(invalid());
    }
    Ok(())
}

fn read_file(directory: &OwnedFd, path: &str, limit: usize) -> io::Result<Vec<u8>> {
    let child = fs::openat2(
        directory,
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        CONFINED,
    )
    .map_err(|_| invalid())?;
    let metadata = fs::fstat(&child).map_err(|_| invalid())?;
    let length = usize::try_from(metadata.st_size).map_err(|_| invalid())?;
    if FileType::from_raw_mode(metadata.st_mode) != FileType::RegularFile
        || metadata.st_uid != rustix::process::geteuid().as_raw()
        || metadata.st_mode & 0o022 != 0
        || metadata.st_nlink != 1
        || length > limit
    {
        return Err(invalid());
    }
    let mut output = Vec::with_capacity(length);
    File::from(child)
        .take((limit + 1) as u64)
        .read_to_end(&mut output)
        .map_err(|_| invalid())?;
    if output.len() != length {
        return Err(invalid());
    }
    Ok(output)
}

fn read_html(directory: &OwnedFd, path: &str) -> io::Result<Vec<u8>> {
    let html = read_file(directory, path, MAX_HTML)?;
    let text = std::str::from_utf8(&html).map_err(|_| invalid())?;
    if !text
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("<!doctype html")
    {
        return Err(invalid());
    }
    Ok(html)
}

fn index_mentions(html: &str, path: &str) -> bool {
    html.contains(&format!("src=\"/{path}\""))
        || html.contains(&format!("src=\"./{path}\""))
        || html.contains(&format!("src=\"{path}\""))
}

fn is_safe_path(path: &str) -> bool {
    path.len() <= 1024
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && !segment.starts_with('.')
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

fn is_manifest_asset(path: &str) -> bool {
    path.starts_with("assets/") && is_safe_path(path)
}

fn asset_type(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => return None,
    })
}

fn response(bytes: Vec<u8>, mime: &'static str, head: bool) -> Response {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer");
    if mime.starts_with("text/html") {
        builder = builder
            .header(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'")
            .header(header::X_FRAME_OPTIONS, "DENY");
    } else if mime == "image/svg+xml" {
        builder = builder.header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; sandbox",
        );
    }
    builder
        .body(if head {
            Body::empty()
        } else {
            Body::from(bytes)
        })
        .expect("static response headers")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use tower::ServiceExt;

    const HOST: &str = "127.0.0.1:49301";
    const BUNDLE: &str = "export const compiled = true;";
    const HTML: &str =
        "<!doctype html><script type=\"module\" src=\"/assets/main-Abcd1234.js\"></script>";
    const MANIFEST: &str =
        r#"{"index.html":{"file":"assets/main-Abcd1234.js","css":["assets/main-Abcd1234.css"]}}"#;

    #[tokio::test]
    async fn manifest_asset_burst_waits_without_exceeding_the_bounded_queue() {
        use std::{future::Future, task::Poll};
        let tree = build_tree();
        let renderer = RendererDist::open(tree.path()).unwrap();
        let router = renderer
            .clone()
            .mount_for_origin(Router::new(), HOST.parse().unwrap());
        let active = renderer
            .0
            .reads
            .clone()
            .try_acquire_many_owned(MAX_ACTIVE_READS as u32)
            .unwrap();
        let request = |path, host| {
            router.clone().oneshot(
                axum::http::Request::get(path)
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let mut queued = (0..MAX_WAITING_READS)
            .map(|_| Box::pin(request("/assets/main-Abcd1234.js", HOST)))
            .collect::<Vec<_>>();
        std::future::poll_fn(|cx| {
            for waiter in &mut queued {
                assert!(waiter.as_mut().poll(cx).is_pending());
            }
            Poll::Ready(())
        })
        .await;
        assert_eq!(renderer.0.read_waiters.available_permits(), 0);
        for (path, host) in [
            ("/assets/private.js", HOST),
            ("/assets/main-Abcd1234.js", "outer.invalid"),
        ] {
            assert_eq!(
                request(path, host).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            request("/assets/main-Abcd1234.js", HOST)
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let first = queued.remove(0);
        drop(queued);
        assert_eq!(
            renderer.0.read_waiters.available_permits(),
            MAX_WAITING_READS - 1
        );
        drop(active);
        let response = first.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), MAX_ASSET).await.unwrap(),
            BUNDLE.as_bytes()
        );
        assert_eq!(
            renderer.0.read_waiters.available_permits(),
            MAX_WAITING_READS
        );
    }

    fn build_tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        std::fs::create_dir(p.join("assets")).unwrap();
        std::fs::create_dir(p.join(".vite")).unwrap();
        std::fs::write(p.join("index.html"), HTML).unwrap();
        std::fs::write(p.join(".vite/manifest.json"), MANIFEST).unwrap();
        std::fs::write(p.join("assets/main-Abcd1234.js"), BUNDLE).unwrap();
        std::fs::write(p.join("assets/main-Abcd1234.css"), "body{margin:0}").unwrap();
        std::fs::write(p.join("assets/private.js"), "not in manifest").unwrap();
        root
    }

    #[tokio::test]
    async fn explicit_renderer_serves_real_build_bytes_and_never_shadows_api() {
        let tree = build_tree();
        let router = RendererDist::open(tree.path()).unwrap().mount_for_origin(
            Router::new().route("/api/known", axum::routing::get(|| async { "known api" })),
            HOST.parse().unwrap(),
        );
        let request = |method, uri| {
            router.clone().oneshot(
                axum::http::Request::builder()
                    .method(method)
                    .header(header::HOST, HOST)
                    .uri(uri)
                    .header(header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        for uri in ["/", "/index.html", "/settings/general"] {
            let result = request(Method::GET, uri).await.unwrap();
            assert_eq!(result.status(), StatusCode::OK);
            assert_eq!(result.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(
                to_bytes(result.into_body(), MAX_HTML).await.unwrap(),
                HTML.as_bytes()
            );
        }
        let result = request(Method::GET, "/assets/main-Abcd1234.js")
            .await
            .unwrap();
        assert_eq!(
            result.headers()[header::CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            to_bytes(result.into_body(), MAX_ASSET).await.unwrap(),
            BUNDLE.as_bytes()
        );
        let result = request(Method::HEAD, "/assets/main-Abcd1234.js")
            .await
            .unwrap();
        assert_eq!(
            result.headers()[header::CONTENT_LENGTH],
            BUNDLE.len().to_string()
        );
        assert!(
            to_bytes(result.into_body(), MAX_ASSET)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            to_bytes(
                request(Method::GET, "/api/known")
                    .await
                    .unwrap()
                    .into_body(),
                MAX_HTML
            )
            .await
            .unwrap(),
            "known api"
        );
        for path in [
            "/api/unknown",
            "/ws/other",
            "/oauth/none",
            "/callback",
            "/assets/private.js",
            "/assets/main-Abcd1234.js.map",
            "/.vite/manifest.json",
            "/src/main.ts",
            "/%2e%2e/index.html",
            "/assets/../index.html",
        ] {
            assert_eq!(
                request(Method::GET, path).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            request(Method::POST, "/").await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        for request in [
            axum::http::Request::get("/").header(header::HOST, "outer.invalid"),
            axum::http::Request::get("/")
                .header(header::HOST, HOST)
                .header("x-forwarded-host", HOST),
            axum::http::Request::get("/")
                .header(header::HOST, HOST)
                .header(header::ORIGIN, "https://outer.invalid"),
        ] {
            let denied = router
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn refuses_source_only_missing_linked_or_oversized_dist_assets() {
        use std::os::unix::fs::symlink;

        let tree = build_tree();
        std::fs::remove_file(tree.path().join(".vite/manifest.json")).unwrap();
        assert!(RendererDist::open(tree.path()).is_err());
        std::fs::write(tree.path().join(".vite/manifest.json"), MANIFEST).unwrap();
        let renderer = RendererDist::open(tree.path()).unwrap();
        let entry = tree.path().join("assets/main-Abcd1234.js");
        std::fs::remove_file(&entry).unwrap();
        symlink(tree.path().join("index.html"), &entry).unwrap();
        assert!(RendererDist::open(tree.path()).is_err());
        let result = renderer
            .mount_for_origin(Router::new(), HOST.parse().unwrap())
            .oneshot(
                axum::http::Request::get("/assets/main-Abcd1234.js")
                    .header(header::HOST, HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND);
        std::fs::remove_file(&entry).unwrap();
        std::fs::File::create(entry)
            .unwrap()
            .set_len(MAX_ASSET as u64 + 1)
            .unwrap();
        assert!(RendererDist::open(tree.path()).is_err());
    }
}
