// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use std::time::Duration;

use actix_web::{
    HttpRequest, HttpResponse, Responder,
    body::BoxBody,
    http::{
        Method,
        header::{Accept, Header},
    },
    mime::{APPLICATION_JSON, TEXT_PLAIN},
    web::{self, Redirect, ServiceConfig, get},
};
use jiff::Timestamp;
use log::{debug, error, info, trace, warn};
use openidconnect::{
    CsrfToken, Nonce, PkceCodeChallenge, RedirectUrl, Scope, core::CoreAuthenticationFlow,
};
use tokio::task::spawn_blocking;

use crate::{
    AppState,
    auth::{ApiKeyPermissions, Auth, gen_cookie},
    background::{HitUpdate, acquire_permit},
    database,
    services::{
        types::{
            BackendConfig,
            ChhotoError::{self, ClientError, InsufficientPermission, ServerError},
            GetReqParams, JSONResponse, OidcCallbackParams, WhoamiRes,
        },
        utils::{self, derive_origin_info, oidc_queue_available, oidc_redirect_once},
    },
};

pub(super) fn get_routes_v1(cfg: &mut ServiceConfig) {
    cfg.route("/all", get().to(getall))
        .route("/siteurl", get().to(siteurl))
        .route("/version", get().to(version))
        .route("/whoami", get().to(whoami))
        .route("/getconfig", get().to(getconfig));
}

pub(super) fn oidc_routes(cfg: &mut ServiceConfig) {
    cfg.route("/login", get().to(oidc_redirect))
        .route("/callback", get().to(oidc_callback));
}

// Return all active links
async fn getall(
    auth: Auth,
    data: web::Data<AppState>,
    params: web::Query<GetReqParams>,
) -> HttpResponse {
    match auth {
        Auth::None { result: _ } => HttpResponse::Unauthorized()
            .content_type(TEXT_PLAIN)
            .body("Unauthorized"),
        Auth::InvalidAPIKey { result } => HttpResponse::Unauthorized().json(result),
        Auth::ValidAPIKey { permissions } if !permissions.list => {
            HttpResponse::Unauthorized().json(JSONResponse::no_permission())
        }
        _ => {
            let server_error = HttpResponse::InternalServerError()
                .content_type(TEXT_PLAIN)
                .body("Something went wrong while loading the links.".to_owned());

            let Ok(permit) = acquire_permit(data.permits.db.clone()).await else {
                return server_error;
            };
            match spawn_blocking(move || {
                let _permit = permit;
                utils::getall_helper(&data.into_inner(), params.into_inner())
            })
            .await
            .map_err(|_| ChhotoError::ServerError)
            .flatten()
            {
                Ok(s) => HttpResponse::Ok().content_type(APPLICATION_JSON).body(s),
                Err(ServerError | InsufficientPermission) => server_error,
                Err(ClientError { reason }) => HttpResponse::BadRequest()
                    .content_type(TEXT_PLAIN)
                    .body(reason),
            }
        }
    }
}

// Get the site URL
// This is deprecated, and might be removed in the future.
// Use /api/getconfig instead
async fn siteurl(data: web::Data<AppState>) -> HttpResponse {
    debug!("Site URL was queried.");
    if let Some(url) = &data.config.site_url {
        HttpResponse::Ok()
            .content_type(TEXT_PLAIN)
            .body(url.clone())
    } else {
        HttpResponse::Ok().content_type(TEXT_PLAIN).body("unset")
    }
}

// Get the version number
// This is deprecated, and might be removed in the future.
// Use /api/getconfig instead
async fn version() -> HttpResponse {
    trace!("Version was queried.");
    let version = utils::get_version();
    let mut out = String::with_capacity(12 + version.len());
    out.push_str("Chhoto URL v");
    out.push_str(&version);
    HttpResponse::Ok().content_type(TEXT_PLAIN).body(out)
}

// Get the user's current role
async fn whoami(data: web::Data<AppState>, req: HttpRequest, auth: Auth) -> HttpResponse {
    trace!("Whoami was queried.");
    let config = &data.config;
    let (admin, permissions) = match auth {
        Auth::ValidSession => (true, ApiKeyPermissions::ALL),
        Auth::ValidAPIKey { permissions } => (permissions == ApiKeyPermissions::ALL, permissions),
        Auth::InvalidAPIKey { .. } => (false, ApiKeyPermissions::NONE),
        Auth::None { .. } => (false, ApiKeyPermissions::NONE),
        Auth::NoAuthNeeded => (true, ApiKeyPermissions::ALL),
    };

    if Accept::parse(&req)
        .is_ok_and(|accept| accept.iter().any(|item| item.item == APPLICATION_JSON))
    {
        let res = WhoamiRes {
            admin,
            permissions,
            public_mode_enabled: config.public_mode,
            password_enabled: config.password.is_some(),
            oidc_enabled: data.oidc_data.is_some(),
        };
        HttpResponse::Ok().json(res)
        // Deprecated: Compatibility mode for older versions, might be removed in a later major release
    } else {
        let res = if admin {
            "admin"
        } else if permissions != ApiKeyPermissions::NONE {
            "user"
        } else if config.public_mode {
            "public"
        } else {
            "nobody"
        };
        HttpResponse::Ok().content_type(TEXT_PLAIN).body(res)
    }
}

// Get some useful backend config
async fn getconfig(auth: Auth, data: web::Data<AppState>) -> HttpResponse {
    trace!("Site config was queried.");
    let config = &data.config;
    let ok_response = || {
        let backend_config = BackendConfig {
            version: utils::get_version(),
            allow_capital_letters: config.allow_capital_letters,
            public_mode: config.public_mode,
            public_mode_expiry_delay: config.public_mode_expiry_delay.unwrap_or_default(),
            allowed_protocols: config.allowed_protocols.clone(),
            site_url: config.site_url.clone(),
            slug_style: config.slug_style.to_string(),
            slug_length: config.slug_length,
            try_longer_slug: config.try_longer_slug,
            frontend_page_size: config.frontend_page_size,
        };
        HttpResponse::Ok().json(backend_config)
    };
    match auth {
        Auth::ValidSession | Auth::NoAuthNeeded => ok_response(),
        Auth::ValidAPIKey { permissions } if permissions.config => ok_response(),
        Auth::ValidAPIKey { .. } => {
            HttpResponse::Unauthorized().json(JSONResponse::no_permission())
        }
        Auth::None { result } | Auth::InvalidAPIKey { result } => {
            if data.config.public_mode {
                ok_response()
            } else {
                HttpResponse::Unauthorized().json(result)
            }
        }
    }
}

// Handle a given shortlink
pub(super) async fn link_handler(
    shortlink: web::Path<String>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> HttpResponse {
    fn respond<R: Responder>(responder: R, req: &HttpRequest) -> HttpResponse<BoxBody> {
        responder.respond_to(req).map_into_boxed_body()
    }
    let shortlink_clone = shortlink.clone();
    let data_clone = data.clone();
    let Ok(permit) = acquire_permit(data.permits.db.clone()).await else {
        return respond(utils::error404(data).await, &req);
    };
    if let Ok(Ok(longlink)) = spawn_blocking(move || {
        let _permit = permit;
        database::find_longlink(&shortlink_clone, &data_clone.into_inner())
    })
    .await
    {
        if let Err(err) = data
            .hits_tx
            .send(HitUpdate::Hit(shortlink.to_owned()))
            .await
        {
            error!("Failed to enqueue hit update after access: {err}");
        }
        if data.config.use_temp_redirect {
            respond(Redirect::to(longlink), &req)
        } else {
            // Defaults to permanent redirection
            respond(Redirect::to(longlink).permanent(), &req)
        }
    } else {
        match *req.method() {
            Method::HEAD => HttpResponse::NotFound().finish(),
            _ => respond(utils::error404(data).await, &req),
        }
    }
}

// OIDC redirect
async fn oidc_redirect(auth: Auth, data: web::Data<AppState>, req: HttpRequest) -> HttpResponse {
    let Some(oidc) = data.oidc_data.as_ref() else {
        return HttpResponse::Forbidden()
            .content_type(TEXT_PLAIN)
            .body("OIDC is disabled.");
    };
    let config = &data.config;
    if config.disable_frontend {
        return HttpResponse::Forbidden()
            .content_type(TEXT_PLAIN)
            .body("Frontend is disabled.");
    }

    let (origin, callback) = derive_origin_info(&req.connection_info());
    let Some(url) = RedirectUrl::new(callback)
        .ok()
        .filter(|_| config.oidc_allowed_origins.contains(&origin))
    else {
        warn!("Bad OIDC origin URL: {origin}");
        return HttpResponse::BadRequest()
            .content_type(TEXT_PLAIN)
            .body("Bad OIDC origin URL.");
    };

    let Ok(oidc) = &mut oidc.lock() else {
        error!("{}", crate::OIDC_MUTEX_ERROR);
        return HttpResponse::InternalServerError()
            .content_type(TEXT_PLAIN)
            .body("Internal server error.");
    };
    let client = oidc.oidc_client.clone().set_redirect_uri(url);
    let secrets = &mut oidc.states;
    if !oidc_queue_available(secrets) {
        warn!("OIDC login queue is full.");
        return HttpResponse::InternalServerError()
            .content_type(TEXT_PLAIN)
            .body("OIDC login is temporarily unavailable.");
    }
    if matches!(auth, Auth::ValidSession) {
        return oidc_redirect_once(&origin).finish();
    }

    // Generate a PKCE challenge.
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();

    let mut client = client.authorize_url(
        CoreAuthenticationFlow::AuthorizationCode,
        CsrfToken::new_random,
        Nonce::new_random,
    );

    if let Some((k, _)) = config.oidc_custom_claim.as_ref() {
        client = client
            .add_scope(Scope::new("profile".to_string()))
            .add_scope(Scope::new(k.clone()));
    }

    // Generate the full authorization URL.
    let (auth_url, csrf_token, nonce) = client.set_pkce_challenge(pkce_challenge).url();
    let state = csrf_token.into_secret();

    secrets.insert(
        state,
        (
            Timestamp::now() + Duration::from_mins(1),
            pkce_verifier,
            nonce,
        ),
    );

    debug!("Attempting OIDC login.");
    oidc_redirect_once(auth_url.as_str()).finish()
}

//OIDC callback
async fn oidc_callback(
    auth: Auth,
    data: web::Data<AppState>,
    params: web::Query<OidcCallbackParams>,
    req: HttpRequest,
) -> HttpResponse {
    let config = &data.config;
    let (mut origin, callback) = derive_origin_info(&req.connection_info());
    if config.oidc_issuer_url.is_none() {
        return HttpResponse::Forbidden()
            .content_type(TEXT_PLAIN)
            .body("OIDC is disabled.");
    };
    if config.disable_frontend {
        HttpResponse::Forbidden()
            .content_type(TEXT_PLAIN)
            .body("Frontend is disabled.");
    }
    if matches!(auth, Auth::ValidSession) {
        info!("Successful OIDC login. (Already had valid session.)");
        return oidc_redirect_once(&origin).finish();
    }

    let Some(oidc_data) = &data.oidc_data else {
        info!("Failed OIDC login.");
        return HttpResponse::InternalServerError()
            .content_type(TEXT_PLAIN)
            .body("OIDC login failed.");
    };

    let Some(url) = RedirectUrl::new(callback)
        .ok()
        .filter(|_| config.oidc_allowed_origins.contains(&origin))
    else {
        warn!("Bad OIDC origin URL: {origin}");
        return HttpResponse::BadRequest()
            .content_type(TEXT_PLAIN)
            .body("Bad OIDC origin URL.");
    };

    if let Err(e) = utils::oidc_verify(
        url,
        params.into_inner(),
        oidc_data,
        &config.oidc_custom_claim,
    )
    .await
    {
        warn!("Failed OIDC login: {e}");
        return HttpResponse::Forbidden().body(match e.as_str() {
            "Custom claim mismatch." => "You don't have enough permissions.",
            "OIDC login window expired." => {
                "Login window expired. You need to complete login within 1 minute."
            }
            _ => "OIDC login failed.",
        });
    }

    let cookie = gen_cookie(true, true, &data.secret_key);
    info!("Successful OIDC login.");

    if config.custom_landing_directory.is_some() {
        origin.push_str("/admin/manage");
    }
    oidc_redirect_once(&origin)
        .cookie(cookie.to_owned())
        .finish()
}

// Healthcheck endpoint
pub(super) async fn health_handler(data: web::Data<AppState>) -> impl Responder {
    let unhealthy = HttpResponse::InternalServerError()
        .content_type(TEXT_PLAIN)
        .body("unhealthy");
    if data.writer.is_poisoned() {
        error!("{}", crate::DB_MUTEX_ERROR);
        return unhealthy;
    }
    if data.oidc_data.as_ref().is_some_and(|m| m.is_poisoned()) {
        error!("{}", crate::OIDC_MUTEX_ERROR);
        return unhealthy;
    }
    if let Ok(db) = data.readers.get()
        && spawn_blocking(move || database::is_database_healthy(&db))
            .await
            .is_ok_and(|r| r.is_ok())
    {
        HttpResponse::Ok().content_type(TEXT_PLAIN).body("healthy")
    } else {
        error!("{}", crate::DB_POOL_ERROR);
        unhealthy
    }
}
