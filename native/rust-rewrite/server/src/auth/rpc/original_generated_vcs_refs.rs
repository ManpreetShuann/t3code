//! Bounded read for the stock branch picker in a verified generated nonrepo.
//! The verified workspace must come from the authenticated fixture owner.

use std::{
    os::fd::AsFd,
    path::{Component, Path},
};

use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags, ResolveFlags},
    io::Errno,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

const MAX_FRAME_BYTES: usize = 4096;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "vcs.listRefs")]
    ListRefs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRefs {
    cwd: String,
    #[serde(default, deserialize_with = "optional_limit")]
    limit: Option<u16>,
}

fn optional_limit<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u16>, D::Error> {
    u16::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedVcsRefsRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    #[serde(rename = "tag")]
    _method: Method,
    id: Value,
    payload: ListRefs,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl GeneratedVcsRefsRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_FRAME_BYTES {
            return None;
        }
        let request: Self = serde_json::from_str(raw).ok()?;
        let id = &request.id;
        let valid_id = id.as_str().is_some_and(|id| {
            !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
        }) || id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_ID);
        (valid_id
            && request.payload.limit.is_none_or(|n| (1..=200).contains(&n))
            && valid_workspace(&request.payload.cwd))
        .then_some(request)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    pub(in crate::auth) fn nonrepo_exit(&self, verified_workspace: &str) -> Option<Value> {
        if self.payload.cwd != verified_workspace || !verified_nonrepo(verified_workspace) {
            return None;
        }
        Some(super::success(
            self.id(),
            json!({
                "refs": [],
                "isRepo": false,
                "hasPrimaryRemote": false,
                "nextCursor": null,
                "totalCount": 0,
            }),
        ))
    }
}

fn valid_workspace(cwd: &str) -> bool {
    let path = Path::new(cwd);
    path.is_absolute()
        && path.parent().is_some()
        && cwd.len() <= 4096
        && !cwd.chars().any(char::is_control)
        && path.components().count() <= 32
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

fn verified_nonrepo(cwd: &str) -> bool {
    // Git may discover a repository in an ancestor. Do not invoke Git or follow
    // symlinks, and count an inaccessible or linked path as unverified.
    Path::new(cwd).ancestors().all(|directory| {
        let Ok(root) = fs::openat2(
            fs::CWD,
            directory,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        ) else {
            return false;
        };
        let not_dotgit = match fs::statat(&root, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => true,
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Directory => fs::openat(
                &root,
                ".git",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .is_ok_and(missing_head),
            _ => false,
        };
        // An actual .git folder or bare repository needs a HEAD entry. An
        // empty, nofollow directory (e.g. a sandbox mount) is not a repository.
        not_dotgit && missing_head(root)
    })
}

fn missing_head(dir: impl AsFd) -> bool {
    matches!(
        fs::statat(dir, "HEAD", AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use super::*;

    fn frame(cwd: &str) -> Value {
        json!({
            "_tag": "Request",
            "id": 15,
            "tag": "vcs.listRefs",
            "payload": {"cwd": cwd, "limit": 100},
            "traceId": "ce4c551bebfac244c7c7f811c64101ed",
            "spanId": "ff48ecaba5d103f7",
            "sampled": true,
            "headers": []
        })
    }

    #[test]
    fn generated_vcs_refs_accepts_stock_frame_and_refuses_other_scope() {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let cwd = tmp.path().to_str().unwrap();
        let request = GeneratedVcsRefsRequest::decode(&frame(cwd).to_string()).unwrap();
        assert_eq!(request.id(), &json!(15));
        assert_eq!(
            request.nonrepo_exit(cwd).unwrap()["exit"]["value"],
            json!({"refs":[],"isRepo":false,"hasPrimaryRemote":false,"nextCursor":null,"totalCount":0})
        );
        assert!(request.nonrepo_exit("/tmp").is_none());

        let mut invalid = frame(cwd);
        invalid["payload"]["limit"] = json!(201);
        assert!(GeneratedVcsRefsRequest::decode(&invalid.to_string()).is_none());
        invalid["payload"]["limit"] = Value::Null;
        assert!(GeneratedVcsRefsRequest::decode(&invalid.to_string()).is_none());
        let mut invalid = frame(cwd);
        invalid["payload"]["refresh"] = json!(true);
        assert!(GeneratedVcsRefsRequest::decode(&invalid.to_string()).is_none());
    }

    #[test]
    fn generated_vcs_refs_requires_actual_nofollow_nonrepo() {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let cwd = workspace.to_str().unwrap();
        let request = GeneratedVcsRefsRequest::decode(&frame(cwd).to_string()).unwrap();
        assert!(request.nonrepo_exit(cwd).is_some());

        fs::write(workspace.join(".git"), "do not read").unwrap();
        assert!(request.nonrepo_exit(cwd).is_none());
        fs::remove_file(workspace.join(".git")).unwrap();
        fs::write(workspace.join("HEAD"), "do not read").unwrap();
        assert!(request.nonrepo_exit(cwd).is_none());
        fs::remove_file(workspace.join("HEAD")).unwrap();
        symlink("missing", tmp.path().join(".git")).unwrap();
        assert!(request.nonrepo_exit(cwd).is_none());
        fs::remove_file(tmp.path().join(".git")).unwrap();

        let git_dir = tmp.path().join(".git");
        fs::create_dir(&git_dir).unwrap();
        assert!(request.nonrepo_exit(cwd).is_some());
        fs::write(git_dir.join("HEAD"), "still do not read").unwrap();
        assert!(request.nonrepo_exit(cwd).is_none());
        fs::remove_dir_all(git_dir).unwrap();

        let link = tmp.path().join("link");
        symlink(&workspace, &link).unwrap();
        let linked = link.to_str().unwrap();
        let request = GeneratedVcsRefsRequest::decode(&frame(linked).to_string()).unwrap();
        assert!(request.nonrepo_exit(linked).is_none());
    }
}
