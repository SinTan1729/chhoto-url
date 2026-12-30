// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use log::{error, info, warn};
use std::{
    collections::HashSet,
    env::{VarError, var},
    fmt::Display,
    fs,
    path::{Path, PathBuf},
};
use url::Url;

use crate::{
    auth::{self, Credential},
    utils::{self, ErrorMessage},
};

const DEFAULT_LISTEN_PORT: u16 = 4567;
const DEFAULT_HEALTH_PORT: u16 = 1729;

#[derive(Clone)]
pub(crate) enum SlugStyle {
    Pair,
    Uid,
}
impl Display for SlugStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::Pair => "Pair",
                Self::Uid => "UID",
            }
        )
    }
}

fn remove_surrounding_quotes(s: &str) -> String {
    match s.as_bytes().first() {
        Some(b'\'') | Some(b'"') | Some(b'`') if s.len() >= 2 => {
            let q = s.as_bytes()[0];
            if s.as_bytes().last() == Some(&q) {
                return s[1..s.len() - 1].to_string();
            }
        }
        _ => {}
    }
    s.to_string()
}
fn remove_trailing_slash(s: &str) -> String {
    if s.as_bytes().last() == Some(&b'/') {
        return (s[0..s.len() - 1]).to_string();
    }
    s.to_string()
}

// This is needed to support old variable names.
// Might be deprecated at a later point.
fn read_config_wrapper(new_name: &str, old_name: &str) -> Option<String> {
    var(new_name)
        .or_else(|e| {
            match e {
        VarError::NotPresent => var(old_name).inspect(|_| {
            warn!(
                "Variable {new_name} was not found, falling back to reading variable {old_name}. \
                Please consider updating your configs."
            );
        }),
        _ => Err(e),
    }
        })
        .ok()
}

// Get db location, and move from old location if needed
fn get_db_location() -> PathBuf {
    if let Some(db_url) = read_config_wrapper("CHHOTO_DB_URL", "db_url")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        info!("Custom database location was provided.");
        return db_url.into();
    }

    let (legacy_location, new_location) = ("/urls.sqlite", "/data/urls.sqlite");
    if let Some(parent) = Path::new(new_location).parent() {
        fs::create_dir_all(parent).expect("Unable to create database directory!");
    }
    let legacy_exists = fs::exists(legacy_location).unwrap_or(false);
    let new_exists = fs::exists(new_location).unwrap_or(false);
    let bak_location = format!("{legacy_location}.bak");

    match (legacy_exists, new_exists) {
        (true, false) => {
            let tmp_location = format!("{new_location}.tmp");
            fs::copy(legacy_location, &tmp_location)
                .expect("Unable to copy database to new location!");
            fs::rename(&tmp_location, new_location).expect("Unable to rename the new database.");
            info!("Migrated database from {legacy_location} to {new_location}.");
            if let Err(e) = fs::rename(legacy_location, &bak_location) {
                warn!("Unable to rename the legacy database: {e}");
            } else {
                info!("Kept a backup of the legacy database at {bak_location}.");
            }
        }
        (true, true) => {
            warn!(
                "Found databases at both {legacy_location} and {new_location}. Using {new_location}."
            );
            warn!(
                "Verify that the legacy database is no longer needed, then remove {legacy_location}."
            );
        }
        (false, false) => {
            info!("No existing database was found. Will create a new one.");
        }
        (false, true) => {
            if fs::exists(&bak_location).unwrap_or(false) {
                warn!(
                    "A leftover backup file exists at {bak_location}. You might want to delete it."
                );
            }
            info!("Existing database found at {new_location}.");
        }
    }
    new_location.into()
}

// Struct for storing some configs only needed for initiation
pub(crate) struct InitConfig {
    pub(crate) port: u16,
    pub(crate) listen_address: String,
    pub(crate) health_port: Option<u16>,
    pub(crate) exit_on_no_auth: bool,
    pub(crate) custom_site_title: Option<String>,
    pub(crate) custom_site_notice: Option<String>,
    pub(crate) cache_control_header: Option<String>,
    pub(crate) use_wal_mode: bool,
    pub(crate) ensure_acid: bool,
    pub(crate) disable_backups: bool,
}

pub(crate) fn read_init() -> InitConfig {
    let listen_address = read_config_wrapper("CHHOTO_LISTEN_ADDRESS", "listen_address")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or(String::from("0.0.0.0"));
    info!("Listening address is set to: {listen_address}");
    let port = read_config_wrapper("CHHOTO_LISTEN_PORT", "port")
        .and_then(|s| {
            s.parse().ok().filter(|&p| p != 0).or_else(|| {
                warn!("Invalid listen port {s} was supplied. Ignoring.");
                None
            })
        })
        .unwrap_or(DEFAULT_LISTEN_PORT);
    info!("Listening port is set to: {port}");

    let health_port = var("CHHOTO_HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .or(Some(DEFAULT_HEALTH_PORT))
        .filter(|&p| {
            if p == 0 {
                warn!("Health port is set to 0. Health checks will be disabled!");
                false
            } else {
                true
            }
        });

    let exit_on_no_auth = var("CHHOTO_EXIT_ON_NO_AUTH").is_ok_and(|s| s.trim() == "True");

    let custom_site_title = var("CHHOTO_CUSTOM_SITE_TITLE")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty())
        .inspect(|t| info!(r#"Found custom site title config: "{t}""#,));
    let custom_site_notice = var("CHHOTO_CUSTOM_SITE_NOTICE")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty())
        .inspect(|n| info!(r#"Found custom site notice config: "{n}""#,));
    let cache_control_header =
        read_config_wrapper("CHHOTO_CACHE_CONTROL_HEADER", "cache_control_header")
            .inspect(|h| info!("Using \"{h}\" as Cache-Control header."))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

    let use_wal_mode = read_config_wrapper("CHHOTO_SQLITE_USE_WAL_MODE", "use_wal_mode")
        .is_some_and(|s| s.trim() == "True");
    if use_wal_mode {
        info!("Using WAL journaling mode for database.");
    } else {
        warn!("Using DELETE journaling mode for database. WAL mode is recommended.");
    }
    let ensure_acid = !read_config_wrapper("CHHOTO_SQLITE_ENSURE_ACID", "ensure_acid")
        .is_some_and(|s| s.trim() == "False");
    if ensure_acid {
        let synchronous = if use_wal_mode { "FULL" } else { "EXTRA" };
        info!("Ensuring ACID compliance, using synchronous pragma: {synchronous}.");
    } else {
        let synchronous = if use_wal_mode { "NORMAL" } else { "FULL" };
        info!("Not ensuring ACID compliance, using synchronous pragma: {synchronous}.")
    }
    let disable_backups = var("CHHOTO_DISABLE_BACKUPS").is_ok_and(|s| s.trim() == "True");
    if disable_backups {
        warn!("Disabling backups.");
    }

    InitConfig {
        port,
        listen_address,
        health_port,
        exit_on_no_auth,
        custom_site_title,
        custom_site_notice,
        cache_control_header,
        use_wal_mode,
        ensure_acid,
        disable_backups,
    }
}

// Struct for storing config read form env vars that might be accessed more than once
#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) db_location: PathBuf,
    pub(crate) disable_frontend: bool,
    pub(crate) site_url: Option<String>,
    pub(crate) public_mode: bool,
    pub(crate) public_mode_expiry_delay: Option<i64>,
    pub(crate) use_temp_redirect: bool,
    pub(crate) allowed_protocols: HashSet<String>,
    pub(crate) password: Option<Credential>,
    pub(crate) api_keys: Option<Credential>,
    pub(crate) slug_style: SlugStyle,
    pub(crate) slug_length: usize,
    pub(crate) try_longer_slug: bool,
    pub(crate) allow_capital_letters: bool,
    pub(crate) custom_landing_directory: Option<String>,
    pub(crate) frontend_page_size: u16,
    pub(crate) oidc_issuer_url: Option<String>,
    pub(crate) oidc_client_id: Option<String>,
    pub(crate) oidc_client_secret: Option<String>,
    pub(crate) oidc_custom_claim: Option<(String, String)>,
    pub(crate) oidc_allowed_origins: HashSet<String>,
}

pub(crate) fn read() -> Result<Config, ErrorMessage> {
    // Err(code, message)
    let db_location = get_db_location();
    info!(
        "Database Location is set to: {}",
        db_location
            .as_os_str()
            .to_str()
            .expect("DB location should be a valid string.")
    );

    let disable_frontend = read_config_wrapper("CHHOTO_DISABLE_FRONTEND", "disable_frontend")
        .is_some_and(|s| s.trim() == "True");
    if disable_frontend {
        info!("Frontend is disabled.")
    };

    // Legacy env variable, Deprecated and will be removed in a future major release
    let hash_algorithm =
        read_config_wrapper("CHHOTO_HASH_ALGORITHM", "hash_algorithm").map(|h| h.trim().to_owned());
    let password_hash_algorithm = var("CHHOTO_PASSWORD_HASH_ALGORITHM")
        .ok()
        .map(|h| h.trim().to_owned())
        .or(hash_algorithm.clone());
    let api_key_hash_algorithm = var("CHHOTO_API_KEY_HASH_ALGORITHM")
        .ok()
        .map(|h| h.trim().to_owned())
        .or(hash_algorithm.clone());
    // If an API key is set, check the security
    let master_api_key = read_config_wrapper("CHHOTO_API_KEY", "api_key")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .inspect(|key| {
            if hash_algorithm.is_none()
                && base64_url::decode(key.as_bytes())
                    .ok()
                    .filter(|b| b.len() >= 64)
                    .is_none()
            {
                warn!(
                    "Provided API key is insecure! \
                    Generated secure key which you may use: {}",
                    auth::gen_key()
                );
            } else {
                info!("Secure Master API key was provided.");
            }
        })
        .map(|s| {
            if api_key_hash_algorithm.is_some() {
                let mut out = remove_surrounding_quotes(&s);
                if api_key_hash_algorithm.as_deref() == Some("SHA512") {
                    out.push_str(":all");
                }
                out
            } else {
                s
            }
        })
        .unwrap_or_default();
    let granular_api_keys = var("CHHOTO_GRANULAR_API_KEYS")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| {
            if api_key_hash_algorithm.as_deref() != Some("SHA512") {
                Err(ErrorMessage {
                    code: 3,
                    message: "Granular API keys need the hash algortithm to be SHA512.".to_string(),
                })
            } else {
                let c = s.trim_matches(';').chars().filter(|c| *c == ';').count();
                info!("Found {} Granular API keys in config.", c + 1);
                Ok(s)
            }
        })
        .transpose()?
        .unwrap_or_default();
    let api_keys = {
        let keys = [master_api_key, granular_api_keys].join(";");
        Some(keys)
            .map(|s| s.trim().trim_matches(';').to_owned())
            .filter(|s| !s.is_empty())
            .map(|keys| Credential::parse(keys, &api_key_hash_algorithm, "API Key"))
    }
    .transpose()?;

    let password = read_config_wrapper("CHHOTO_PASSWORD", "password")
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            let s = if password_hash_algorithm.is_some() {
                remove_surrounding_quotes(&s)
            } else {
                s
            };
            Credential::parse(s, &password_hash_algorithm, "Password")
        })
        .transpose()
        .inspect_err(|_| warn!("No password was provided!"))?;

    let public_mode =
        read_config_wrapper("CHHOTO_PUBLIC_MODE", "public_mode") == Some(String::from("Enable"));
    let public_mode_expiry_delay = read_config_wrapper(
        "CHHOTO_PUBLIC_MODE_EXPIRY_DELAY",
        "public_mode_expiry_delay",
    )
    .and_then(|s| s.parse::<i64>().ok())
    .filter(|&s| s > 0);
    if public_mode {
        if let Some(delay) = public_mode_expiry_delay {
            info!("Enabling public mode with an enforced expiry delay of {delay} seconds.");
        } else {
            info!("Enabling public mode with no enforced expiry delay.");
        }
    }

    let use_temp_redirect = read_config_wrapper("CHHOTO_REDIRECT_METHOD", "redirect_method")
        == Some(String::from("TEMPORARY"));
    if use_temp_redirect {
        info!("Using Temporary redirection.");
    } else {
        info!("Using Permanent redirection (default).")
    }

    let mut allowed_protocols: HashSet<String> = ["http", "https", "ftp", "magnet"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if let Ok(protocols) = var("CHHOTO_EXTRA_PROTOCOLS") {
        for protocol in protocols.split(&[',', ' ']).filter(|p| !p.is_empty()) {
            if protocol.chars().all(|c| c.is_alphanumeric()) {
                allowed_protocols.insert(protocol.to_owned());
            } else {
                warn!("Skipping malformed protocol: {protocol}.")
            }
        }
    }
    info!("Allowed protocols: {:?}", allowed_protocols);

    // If the site_url env variable exists
    let site_url = if let Some(provided_url) = read_config_wrapper("CHHOTO_SITE_URL", "site_url")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        let url = remove_surrounding_quotes(&provided_url);
        let mut url = remove_trailing_slash(&url);
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            warn!("No scheme supplied for site url {url}, defaulting to https.");
            url = format!("https://{url}");
        }

        match Url::parse(&url) {
            Ok(u) => {
                if ["http", "https"].contains(&u.scheme()) {
                    Some(url)
                } else {
                    error!(
                        "Bad scheme {} supplied for provided site url {url}. Ignoring the config.",
                        u.scheme(),
                    );
                    None
                }
            }
            Err(url::ParseError::RelativeUrlWithoutBase) => {
                warn!("No scheme supplied for site url {url}, defaulting to https.");
                let u = format!("https://{url}");
                if Url::parse(&u).is_ok() {
                    Some(u)
                } else {
                    error!("Bad URL even after adding HTTPS. Ignoring the config.");
                    None
                }
            }
            Err(e) => {
                error!("Error while processing the provided site url {url}: {e}");
                None
            }
        }
    } else {
        // Site URL is not configured
        warn!("The CHHOTO_SITE_URL environment variable is not configured.");
        None
    };
    if let Some(u) = &site_url {
        info!("Configured Site URL: {}", u);
    }

    let mut oidc_allowed_origins = HashSet::new();
    let oidc_issuer_url = var("CHHOTO_OIDC_ISSUER_URL")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty())
        .filter(|_| {
            if site_url.is_none() {
                warn!("Site URL must be non empty for OIDC to work.");
            }
            site_url.is_some()
        })
        .map(|u| {
            let parsed = Url::parse(&u).map_err(|_| ErrorMessage {
                code: 1,
                message: "Invalid OIDC Issuer URL was provided.".to_string(),
            })?;
            if parsed.scheme() != "https" {
                return Err(ErrorMessage {
                    code: 1,
                    message: "OIDC Issuer URL must be HTTPS.".to_string(),
                });
            }
            Ok(u)
        })
        .transpose()?;
    if let Some(ref u) = oidc_issuer_url {
        info!("Enabling OIDC with issuer url: {u}");
        oidc_allowed_origins.insert(
            site_url
                .clone()
                .expect("Site URL must be non empty at this point."),
        );
    }
    let oidc_client_id = var("CHHOTO_OIDC_CLIENT_ID")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty() && oidc_issuer_url.is_some());
    let oidc_client_secret = var("CHHOTO_OIDC_CLIENT_SECRET")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty() && oidc_issuer_url.is_some());
    let oidc_custom_claim = var("CHHOTO_OIDC_CUSTOM_CLAIM")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .filter(|s| !s.is_empty() && oidc_issuer_url.is_some())
        .map(|s| {
            let (field, value) = s.split_once('=').unwrap_or_default();
            (field.to_string(), value.to_string())
        });
    if oidc_custom_claim
        .as_ref()
        .is_some_and(|(f, v)| f.is_empty() || v.is_empty())
    {
        return Err(ErrorMessage {
            code: 2,
            message: "Invalid CHHOTO_OIDC_CUSTOM_CLAIM. Expected field=value.".to_string(),
        });
    };
    if let Some(urls) = var("CHHOTO_OIDC_EXTRA_ORIGINS")
        .ok()
        .map(|s| remove_surrounding_quotes(s.trim()))
        .map(|s| remove_trailing_slash(&s))
        .filter(|s| !s.is_empty() && oidc_issuer_url.is_some())
    {
        for url in urls.split(&[',', ' ']).filter(|p| !p.is_empty()) {
            if Url::parse(url).is_ok_and(|u| ["http", "https"].contains(&u.scheme())) {
                oidc_allowed_origins.insert(url.to_owned());
            } else {
                warn!("Skipping malformed protocol: {url}.")
            }
        }
    };
    if oidc_issuer_url.is_some() {
        info!("OIDC allowed origins: {:?}", oidc_allowed_origins);
    }

    let slug_length = read_config_wrapper("CHHOTO_SLUG_LENGTH", "slug_length")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(8)
        .clamp(4, 32);
    let try_longer_slug = read_config_wrapper("CHHOTO_TRY_LONGER_SLUG", "try_longer_slug")
        .is_some_and(|s| s.trim() == "True");
    let slug_style =
        match read_config_wrapper("CHHOTO_SLUG_STYLE", "slug_style").map(|s| s.trim().to_owned()) {
            Some(style) if style == "UID" => {
                info!("Using UID slugs with length {slug_length}.");
                if try_longer_slug {
                    info!("Will retry with a longer slug upon collision.");
                }
                SlugStyle::Uid
            }
            _ => {
                info!("Using adjective-noun pair slugs.");
                SlugStyle::Pair
            }
        };

    let allow_capital_letters =
        read_config_wrapper("CHHOTO_ALLOW_CAPITAL_LETTERS", "allow_capital_letters")
            .is_some_and(|s| s.trim() == "True");
    if allow_capital_letters {
        info!("Capital letters will be allowed in links.");
    } else {
        info!("Capital letters won't be allowed in links.");
    }

    let custom_landing_directory = read_config_wrapper(
        "CHHOTO_CUSTOM_LANDING_DIRECTORY",
        "custom_landing_directory",
    )
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
    .filter(|s| utils::is_custom_landing_directory_valid(s))
    .inspect(|s| {
        info!("Custom landing directory is set to {s}.");
        info!("The dashboard will be available at /admin/manage/");
    });

    let frontend_page_size = var("CHHOTO_FRONTEND_PAGE_SIZE")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&s| s >= 1)
        .inspect(|s| info!("Frontend page size is set to {s}."))
        .unwrap_or(10);

    Ok(Config {
        db_location,
        disable_frontend,
        site_url,
        public_mode,
        public_mode_expiry_delay,
        use_temp_redirect,
        allowed_protocols,
        password,
        api_keys,
        slug_style,
        slug_length,
        try_longer_slug,
        allow_capital_letters,
        custom_landing_directory,
        frontend_page_size,
        oidc_issuer_url,
        oidc_client_id,
        oidc_client_secret,
        oidc_custom_claim,
        oidc_allowed_origins,
    })
}
