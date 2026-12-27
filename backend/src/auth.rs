// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use actix_web::{
    Error, FromRequest, HttpRequest,
    cookie::{Cookie, CookieJar, Key, SameSite, time::Duration},
    dev::Payload,
    http::header::HeaderMap,
    web,
};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use constant_time_eq::constant_time_eq;
use log::{debug, error, info, warn};
use serde::Serialize;
use sha2::{Digest, Sha512};
use std::{collections::HashMap, pin::Pin};
use std::{sync::Arc, time::SystemTime};
use tokio::{sync::Semaphore, task::spawn_blocking};

use crate::{AppState, services::types::JSONResponse};
use crate::{background::acquire_permit, utils::ErrorMessage};

const API_HEADER: &str = "X-API-Key";
pub(crate) const COOKIE_NAME: &str = "chhoto-url-auth";
const COOKIE_VALUE_PASSWORD: &str = "chhoto-url-password";
const COOKIE_VALUE_OIDC: &str = "chhoto-url-oidc";

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ApiKeyPermissions {
    pub(crate) create: bool,
    pub(crate) read: bool,
    pub(crate) list: bool,
    pub(crate) config: bool,
    pub(crate) edit: bool,
    pub(crate) delete: bool,
}
impl ApiKeyPermissions {
    pub(crate) const ALL: Self = Self {
        create: true,
        read: true,
        list: true,
        config: true,
        edit: true,
        delete: true,
    };
    pub(crate) const NONE: Self = Self {
        create: false,
        read: false,
        list: false,
        config: false,
        edit: false,
        delete: false,
    };
}

#[derive(Clone)]
pub(crate) enum Credential {
    Plain(String),
    Argon2(Arc<argon2::PasswordHash>),
    SHA512(HashMap<Arc<[u8; 64]>, ApiKeyPermissions>),
}
impl Credential {
    pub(crate) fn parse(
        val: String,
        hash_algorithm: &Option<String>,
        name: &str,
    ) -> Result<Self, ErrorMessage> {
        let error_message = ErrorMessage {
            code: 3,
            message: "Chhoto URL exit due to bad auth!".to_string(),
        };
        let recommended = if name == "Password" {
            "Argon2"
        } else {
            "SHA512"
        };
        match hash_algorithm.as_deref() {
            Some("Argon2") => match PasswordHash::new(&val) {
                Ok(hash) => {
                    info!(
                        "Using Argon2 for {name} verification.{}",
                        if recommended == "Argon2" {
                            ""
                        } else {
                            " Argon2 is recommended."
                        }
                    );
                    Ok(Credential::Argon2(hash.into()))
                }
                Err(e) => {
                    error!("Invalid Argon2 hash was provided for {name}: {e}");
                    Err(error_message)
                }
            },
            Some("SHA512") => {
                let mut map = HashMap::new();
                for entry in val.split(';') {
                    let Some((key_str, perm_str)) = entry.split_once(':') else {
                        error!("Bad API key format in {entry}.");
                        return Err(error_message);
                    };
                    match base64_url::decode(&key_str) {
                        Ok(hash) => {
                            let mut perm = ApiKeyPermissions::NONE;
                            if perm_str == "all" {
                                perm = ApiKeyPermissions::ALL;
                            } else {
                                for p in perm_str.split(',') {
                                    match p {
                                        "create" => perm.create = true,
                                        "read" => perm.read = true,
                                        "list" => perm.list = true,
                                        "config" => perm.config = true,
                                        "edit" => perm.edit = true,
                                        "delete" => perm.delete = true,
                                        _ => {
                                            return {
                                                error!("Bad permission for API key {key_str}");
                                                Err(error_message)
                                            };
                                        }
                                    }
                                }
                            }
                            info!(
                                "Using SHA512 for {name} verification.{}",
                                if recommended == "SHA512" {
                                    ""
                                } else {
                                    " SHA512 is recommended."
                                }
                            );
                            let Ok(hash): Result<[u8; 64], _> = hash.try_into() else {
                                error!(
                                    "Invalid SHA512 hash was provided for {name}. I must be 64 bytes."
                                );
                                return Err(error_message);
                            };
                            map.insert(hash.into(), perm);
                        }
                        Err(e) => {
                            error!("Invalid SHA512 hash was provided for {name}: {e}");
                            return Err(error_message);
                        }
                    }
                }
                Ok(Credential::SHA512(map))
            }

            None => {
                warn!("Using plaintext for {name} verification! {recommended} is recommended.");
                Ok(Credential::Plain(val))
            }
            _ => {
                warn!("Bad hashing algorithm was provided for {name}! Treating it as plaintext.");
                Ok(Credential::Plain(val))
            }
        }
    }

    pub(crate) async fn validate(
        &self,
        provided: String,
        permit: Arc<Semaphore>,
    ) -> Result<ApiKeyPermissions, ()> {
        let Ok(permit) = acquire_permit(permit).await else {
            warn!("Auth verifier threads are full!");
            return Err(());
        };
        let cred = self.to_owned();
        match cred {
            // Semaphore is checked before this in is_api_ok
            Self::Argon2(hash) => spawn_blocking(move || {
                let _permit = permit;
                Argon2::default()
                    .verify_password(provided.as_bytes(), hash.as_ref())
                    .is_ok()
            })
            .await
            .map_err(|e| warn!("Something went wrong while verfying credential: {e}"))
            .map(|b| {
                if b {
                    ApiKeyPermissions::ALL
                } else {
                    ApiKeyPermissions::NONE
                }
            }),
            Self::SHA512(map) => {
                let provided: [u8; 64] = Sha512::digest(provided.as_bytes())
                    .try_into()
                    .map_err(|e| warn!("Something went wrong while verfying credential: {e}"))?;
                map.get(&provided).cloned().ok_or(())
            }
            Self::Plain(value) => {
                // If hashing is not enabled, use the plaintext API key for matching
                Ok(if constant_time_eq(value.as_bytes(), provided.as_bytes()) {
                    ApiKeyPermissions::ALL
                } else {
                    ApiKeyPermissions::NONE
                })
            }
        }
    }
}

// Read API key from header and process it
async fn is_api_ok(
    headers: &HeaderMap,
    api_key: Option<Credential>,
    data: web::Data<AppState>,
) -> Result<ApiKeyPermissions, JSONResponse> {
    let api_header = headers.get(API_HEADER).and_then(|h| h.to_str().ok());
    // If the api_key environment variable exists
    if let Some(key) = api_key {
        // If the header exists
        if let Some(header) = api_header {
            // If the header is correct
            get_key_permissions(header.to_string(), key, data.permits.auth.clone())
                .await
                .map_err(|e| JSONResponse {
                    success: false,
                    error: true,
                    reason: e,
                }) // The header may not exist when the user logs in through the web interface, so allow a request with no header.
        // Further authentication checks will be conducted in services.rs
        } else {
            // Due to the implementation of this result in services.rs, this JSON object will not be outputted.
            Err(JSONResponse {
                success: false,
                error: false,
                reason: "No valid authentication.".to_owned(),
            })
        }
    } else {
        // If the API key isn't set, but an API Key header is provided
        Err(if api_header.is_some() {
            JSONResponse {
                success: false,
                error: true,
                reason: "API key authentication is disabled.".to_owned(),
            }
        } else {
            JSONResponse {
                success: false,
                error: false,
                reason: "No valid authentication.".to_owned(),
            }
        })
    }
}

// Validate API key
async fn get_key_permissions(
    provided_key: String,
    api_key: Credential,
    permit: Arc<Semaphore>,
) -> Result<ApiKeyPermissions, String> {
    // Check if API Key is hashed using Argon2. More algorithms maybe added later.
    let Ok(permissions) = api_key.validate(provided_key, permit).await else {
        warn!("Error verifying API key.");
        return Err("API key validation temporarily unavailable.".to_string());
    };
    debug!("Server accessed with API key.");
    if permissions == ApiKeyPermissions::NONE {
        warn!("Incorrect API key was provided.");
        Err("Wrong API key.".to_string())
    } else {
        debug!("Server accessed with API key.");
        Ok(permissions)
    }
}

// Generate an API key if the user doesn't specify a secure key
pub(crate) fn gen_key() -> String {
    base64_url::encode(Key::generate().master())
}

// Validate a session
fn is_cookie_valid(cookie: Cookie, key: &Key) -> bool {
    let mut jar = CookieJar::new();
    jar.add_original(cookie.into_owned());
    if let Some(token) = jar.private(key).get(COOKIE_NAME) {
        let token_parts = token.value().split_once(';');
        if let Some((marker, expiry)) = token_parts {
            let time_now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("Time went backwards!")
                .as_secs();
            (marker == COOKIE_VALUE_PASSWORD || marker == COOKIE_VALUE_OIDC)
                && time_now < expiry.parse::<u64>().unwrap_or(0)
        } else {
            false
        }
    } else {
        false
    }
}

// Enum for auth state
pub(crate) enum Auth {
    ValidAPIKey { permissions: ApiKeyPermissions },
    ValidSession,
    NoAuthNeeded,
    None { result: JSONResponse },
    InvalidAPIKey { result: JSONResponse },
}
// Extractor for authentication
impl FromRequest for Auth {
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Auth, actix_web::Error>>>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        let req = req.clone();
        let data = req
            .app_data::<web::Data<AppState>>()
            .expect("Appstate wasn't created yet. THIS SHOULD NEVER OCCUR!!!")
            .clone();
        let api_key = data.config.api_key.clone();
        let no_password = data.config.password.is_none();
        let no_oidc = data.oidc_data.is_none();
        let frontend_disabled = data.config.disable_frontend;

        Box::pin(async move {
            match is_api_ok(req.headers(), api_key, data.clone()).await {
                Ok(permissions) => return Ok(Auth::ValidAPIKey { permissions }),
                Err(json) if json.error => return Ok(Auth::InvalidAPIKey { result: json }),
                Err(json) => {
                    if frontend_disabled {
                        return Ok(Auth::None {
                            result: JSONResponse {
                                success: false,
                                error: true,
                                reason: "Frontend is disabled.".to_string(),
                            },
                        });
                    }

                    if no_password && no_oidc {
                        return Ok(Auth::NoAuthNeeded);
                    }

                    if let Some(cookie) = req.cookie(COOKIE_NAME)
                        && is_cookie_valid(cookie, &data.secret_key)
                    {
                        return Ok(Auth::ValidSession);
                    }

                    Ok(Auth::None { result: json })
                }
            }
        })
    }
}

// Generate a new token for usage in cookie
pub(crate) fn gen_cookie(remember: bool, oidc: bool, secret_key: &Key) -> Cookie<'static> {
    let token_text = if oidc {
        COOKIE_VALUE_OIDC
    } else {
        COOKIE_VALUE_PASSWORD
    };

    let remember_sec = if remember {
        604800 // 7 days
    } else {
        900 // 15 minutes
    };
    let time = (SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("Time went backwards!")
        .as_secs()
        + remember_sec)
        .to_string(); // Valid for 7 days
    let mut val = String::with_capacity(token_text.len() + time.len() + 1);
    val.push_str(token_text);
    val.push(';');
    val.push_str(&time);

    let mut jar = CookieJar::new();
    let mut cookie = Cookie::build(COOKIE_NAME, val)
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax);
    if remember {
        cookie = cookie.max_age(Duration::days(7));
    }

    jar.private_mut(secret_key).add(cookie.finish());
    jar.delta()
        .next()
        .expect("Cookie jar delta should always succeed.")
        .to_owned()
}
