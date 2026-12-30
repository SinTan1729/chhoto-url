// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use actix_web::cookie::Key;
use argon2::{Params, PasswordHash};
use log::{error, info, trace, warn};
use regex::Regex;
use rusqlite::Connection;
use std::{
    convert::TryFrom,
    env::var,
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
    thread::available_parallelism,
};
use tokio::sync::Semaphore;

use crate::{
    Semaphores,
    auth::{self, Credential::Argon2},
    config::{Config, InitConfig},
};

fn copy_frontend(src: &str, dst: &str) -> io::Result<()> {
    fn copy_contents(src: &Path, dst: &Path) -> io::Result<()> {
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let from = entry.path();
            let to = dst.join(entry.file_name());

            if entry.file_type()?.is_dir() {
                fs::create_dir(&to)?;
                copy_contents(&from, &to)?;
            } else if entry.file_type()?.is_file() {
                match fs::hard_link(&from, &to) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                        fs::copy(&from, &to)?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        Ok(())
    }

    fs::create_dir_all(dst)?;

    for entry in fs::read_dir(dst)? {
        let path = entry?.path();

        if path.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }

    copy_contents(Path::new(src), Path::new(dst))
}

pub(crate) fn get_frontend_location() -> (String, String) {
    let (src, dst) = if Path::new("./frontend/base/index.html").is_file() {
        ("./frontend/base", "./frontend/final")
    } else {
        ("./frontend", "./frontend-final")
    };
    (src.to_string(), dst.to_string())
}
fn change_title(title: &str, dir: &str) -> io::Result<()> {
    let mut html = fs::read_to_string(format!("{dir}/index.html"))?;
    let re1 = Regex::new(r#"<span>(\s?)Chhoto URL<\/span>"#).unwrap();
    let re2 = Regex::new(r#"<title>Chhoto URL<\/title>"#).unwrap();
    let re3 = Regex::new(r#"<meta\s+property="og:title"\s+content="[^"]*"( />|>)"#).unwrap();

    html = re1
        .replace(&html, format!("<span>${{1}}{title}</span>"))
        .to_string();
    html = re2
        .replace(
            &html,
            format!("<title>{title} - Powered by Chhoto URL</title>"),
        )
        .to_string();
    html = re3
        .replace(
            &html,
            format!(r#"<meta property="og:title" content="{title} - Powered by Chhoto URL"$1"#),
        )
        .to_string();

    fs::write(format!("{dir}/index.html.tmp"), html)?;
    fs::rename(format!("{dir}/index.html.tmp"), format!("{dir}/index.html"))?;
    Ok(())
}
fn change_notice(notice: &str, dir: &str) -> io::Result<()> {
    let mut html = fs::read_to_string(format!("{dir}/index.html"))?;
    let re = Regex::new(r#"<div id=("?notice"?)><\/div>"#).unwrap();

    html = re
        .replace(&html, format!(r#"<div id=${{1}}>{notice}</div>"#))
        .to_string();

    fs::write(format!("{dir}/index.html.tmp"), html)?;
    fs::rename(format!("{dir}/index.html.tmp"), format!("{dir}/index.html"))?;
    Ok(())
}

pub(crate) fn apply_custom_parts(config: &InitConfig) -> io::Result<String> {
    let (src, dst) = get_frontend_location();
    if config.custom_site_title.is_some() || config.custom_site_notice.is_some() {
        copy_frontend(&src, &dst)?;
    } else {
        let _ = fs::remove_dir(Path::new(&dst));
        return Ok(src.to_string());
    }

    if let Some(title) = config.custom_site_title.as_deref() {
        change_title(title, &dst)?;
    };
    if let Some(notice) = config.custom_site_notice.as_deref() {
        change_notice(notice, &dst)?;
    }

    Ok(dst.to_string())
}

pub(crate) fn is_custom_landing_directory_valid(loc: &str) -> bool {
    let result: Option<bool> = (|| {
        fs::read_dir(loc).ok()?.try_fold(true, |_, entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?;

            if path.is_dir() && ["oidc", "api", "admin"].contains(&name) {
                warn!("Forbidden directory: {}", name);
                return Some(false);
            }
            if path.is_file() && name != "index.html" {
                warn!("Forbidden file: {}", name);
                return Some(false);
            }
            Some(true)
        })
    })();

    result.unwrap_or(false)
}

pub(crate) fn generate_key() -> Key {
    let key = match var("CHHOTO_SESSION_MASTER_KEY")
        .ok()
        .map(|value| value.trim().to_owned())
    {
        Some(value) => {
            let key = base64_url::decode(value.as_bytes())
                .ok()
                .filter(|b| b.len() >= 64);

            match key {
                Some(key) => {
                    info!("Using provided session master key.");
                    Some(Key::from(&key))
                }
                None => {
                    warn!(
                        "Provided session master key is invalid. \
                        Generated secure key which you may use: {}",
                        auth::gen_key()
                    );
                    None
                }
            }
        }
        None => None,
    };

    key.unwrap_or(Key::generate())
}

fn max_argon2_concurrency(hash: &PasswordHash) -> usize {
    use std::{fs, path::Path};

    const APP_HEADROOM: u64 = 50 * 1024 * 1024;
    const UNLIMITED_THRESHOLD: u64 = 1 << 60;

    let params = Params::try_from(hash).expect("Invalid Argon2 parameters");
    let required = (params.block_count() as u64) * 1024;

    let read = |path: &Path| -> Option<u64> { fs::read_to_string(path).ok()?.trim().parse().ok() };

    let mut available = None;
    let mut cgroup_v2 = false;

    // Cgroup v2: inspect the current cgroup and all its ancestors.
    if let Ok(content) = fs::read_to_string("/proc/self/cgroup")
        && let Some(cgroup) = content.lines().find_map(|line| line.strip_prefix("0::"))
    {
        cgroup_v2 = true;

        let root = Path::new("/sys/fs/cgroup");
        let leaf = root.join(cgroup.trim_start_matches('/'));

        for dir in leaf.ancestors() {
            if !dir.starts_with(root) {
                break;
            }
            let Ok(max) = fs::read_to_string(dir.join("memory.max")) else {
                continue;
            };
            let max = max.trim();
            if max == "max" {
                continue;
            }
            let Ok(max) = max.parse::<u64>() else {
                continue;
            };
            let Some(current) = read(&dir.join("memory.current")) else {
                continue;
            };
            let remaining = max.saturating_sub(current);
            available = Some(available.map_or(remaining, |prev: u64| prev.min(remaining)));
        }
    }

    // Cgroup v1: inspect the current cgroup and its ancestors.
    if !cgroup_v2
        && let Ok(content) = fs::read_to_string("/proc/self/cgroup")
        && let Some(cgroup) = content.lines().find_map(|line| {
            let (controllers, path) = line.split_once(':')?;
            controllers
                .split(',')
                .any(|controller| controller == "memory")
                .then_some(path)
        })
    {
        let root = Path::new("/sys/fs/cgroup/memory");
        let leaf = root.join(cgroup.trim_start_matches('/'));

        for dir in leaf.ancestors() {
            if !dir.starts_with(root) {
                break;
            }
            let Some(max) = read(&dir.join("memory.limit_in_bytes")) else {
                continue;
            };
            if max >= UNLIMITED_THRESHOLD {
                continue;
            }
            let Some(current) = read(&dir.join("memory.usage_in_bytes")) else {
                continue;
            };
            let remaining = max.saturating_sub(current);
            available = Some(available.map_or(remaining, |prev: u64| prev.min(remaining)));
        }
    }

    // Host memory fallback when no finite cgroup limit was found.
    let available = available.or_else(|| {
        fs::read_to_string("/proc/meminfo")
            .ok()?
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;

                (key == "MemAvailable")
                    .then(|| value.split_whitespace().next()?.parse::<u64>().ok())
                    .flatten()
                    .map(|kb| kb * 1024)
            })
    });

    available
        .map(|available| available.saturating_sub(APP_HEADROOM))
        .map(|available| (available / required) as usize)
        .unwrap_or(1)
}

pub(crate) fn get_permit_values(config: &Config, wal: bool) -> Result<Semaphores, ErrorMessage> {
    let threads = available_parallelism().map(usize::from).unwrap_or(2);

    let password_argon2_concurrency = match config.password.as_ref() {
        Some(Argon2(p)) => max_argon2_concurrency(p),
        _ => threads,
    };
    let api_key_argon2_concurrency = match config.api_keys.as_ref() {
        Some(Argon2(p)) => max_argon2_concurrency(p),
        _ => threads,
    };
    let argon2_concurrency = password_argon2_concurrency
        .min(api_key_argon2_concurrency)
        .min(threads);
    if argon2_concurrency == 0 {
        return Err(ErrorMessage {
            code: 2,
            message: "Not enough memory allocated for Argon2 hashing.".to_string(),
        });
    }

    let db_concurrency = if wal { 4 * threads } else { threads.min(4) };

    trace!("Chosen values for semaphores are db: {db_concurrency}, argon2: {argon2_concurrency}");
    Ok(Semaphores {
        auth: Arc::new(Semaphore::new(argon2_concurrency)),
        db: Arc::new(Semaphore::new(db_concurrency)),
    })
}

pub(crate) struct ErrorMessage {
    pub(crate) code: i32,
    pub(crate) message: String,
}

pub(crate) fn print_error_and_exit(
    ErrorMessage { code, message }: ErrorMessage,
    db: Option<&Mutex<Connection>>,
) -> ! {
    error!("{message}");
    if let Some(mutex) = db {
        let conn = mutex.lock().expect(crate::DB_MUTEX_ERROR);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    }
    log::logger().flush();
    std::process::exit(code);
}
