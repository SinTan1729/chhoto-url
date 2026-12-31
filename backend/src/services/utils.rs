// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use actix_files::NamedFile;
use actix_web::{
    HttpResponse, HttpResponseBuilder, Responder,
    dev::ConnectionInfo,
    http::{
        StatusCode,
        header::{CACHE_CONTROL, LOCATION},
    },
    web,
};
use jiff::Timestamp;
use log::{debug, error, warn};
use nanorand::{Rng, tls::TlsWyRand};
use openidconnect::{
    AccessTokenHash, AuthorizationCode, Nonce, OAuth2TokenResponse, PkceCodeVerifier, RedirectUrl,
    TokenResponse,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    env,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Url;

use crate::{
    AppState,
    auth::{ApiKeyPermissions, Auth, Credential},
    config::{Config, SlugStyle},
    database::{self, add_links},
    oidc::OidcData,
    services::types::{
        ChhotoError::{self, ClientError, InsufficientPermission, ServerError},
        EditURLRequest, GetReqParams, OidcCallbackParams, OneOrMany,
    },
};

// Struct for reading link pairs sent during API call for new link
#[derive(Deserialize, Clone)]
pub(crate) struct NewURLRequest {
    #[serde(default)]
    pub(crate) shortlink: String,
    pub(crate) longlink: String,
    pub(crate) expiry_delay: Option<i64>,
    pub(crate) notes: Option<String>,
}

// Only allow safe URI schemes
#[inline]
fn is_longlink_valid(link: Option<&str>, allowed_protocols: &HashSet<String>) -> bool {
    let Some(link) = link else {
        return true;
    };
    let parts = Url::parse(link);
    parts.is_ok_and(|u| allowed_protocols.contains(&u.scheme().to_owned()))
}

// Only have a-z, 0-9, - and _ as valid characters in a shortlink
#[inline]
fn is_shortlink_valid(link: &str, allow_capital_letters: bool) -> bool {
    if allow_capital_letters {
        link.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    } else {
        link.chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || c == '_' || c == '-')
    }
}

// Disallowed for search
fn is_disallowed_char(c: char) -> bool {
    let cp = c as u32;

    c.is_control() && c != '\n' && c != '\r'
        || cp == 0x200B
        || cp == 0xFEFF
        || (0xFDD0..=0xFDEF).contains(&cp)
        || cp & 0xFFFF == 0xFFFE
        || cp & 0xFFFF == 0xFFFF
}
// Only have printable ascii characters as valid characters in notes
#[inline]
fn is_note_valid(note: &Option<String>) -> bool {
    note.as_ref()
        .is_none_or(|n| !n.chars().any(is_disallowed_char))
}

// Only have a-z, 0-9, - and _ as valid characters in a shortlink
#[inline]
fn normalize_filter(link: &str) -> Option<String> {
    if link.chars().count() < 3
        || link
            .chars()
            .any(|c| is_disallowed_char(c) || c == '\n' || c == '\r')
    {
        return None;
    }

    let mut out = String::with_capacity(link.len());
    let mut last_was_space = true;
    for c in link.chars() {
        if c == ' ' {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(c);
            last_was_space = false;
        }
    }

    let normalized = out.trim();
    if normalized.chars().count() < 3 {
        return None;
    }
    Some(format!("\"{}\"", normalized.replace('"', "\"\"")))
}

// Simply get the version string
pub(crate) fn get_version() -> String {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const GIT_COMMIT: Option<&str> = option_env!("CARGO_GIT_COMMIT");

    match GIT_COMMIT {
        Some(commit) if !commit.trim().is_empty() => {
            let mut out = String::with_capacity(VERSION.len() + commit.len() + 5);
            out.push_str(VERSION);
            out.push_str("-dev+");
            out.push_str(commit);
            out
        }
        _ => VERSION.to_owned(),
    }
}

// Request the DB for all URLs
pub(super) fn getall_helper(data: &AppState, params: GetReqParams) -> Result<String, ChhotoError> {
    let page_after = match params.page_after {
        Some(s) if s.is_empty() => {
            return Err(ChhotoError::ClientError {
                reason: "Invalid page_after was supplied!".to_owned(),
            });
        }
        other => other,
    };
    let page_no = match params.page_no {
        Some(n) if n <= 0 => {
            return Err(ChhotoError::ClientError {
                reason: "Invalid page_no was supplied!".to_owned(),
            });
        }
        other => other,
    };
    let page_size = params.page_size.filter(|&n| n > 0);
    let filter = params
        .filter
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            normalize_filter(&s).ok_or(ChhotoError::ClientError {
                reason: "Invalid filter was supplied!".to_owned(),
            })
        })
        .transpose()?;
    let db = data.readers.get().map_err(|_| {
        error!("{}", crate::DB_POOL_ERROR);
        ChhotoError::ServerError
    })?;
    let links = database::getall(&db, page_after.as_deref(), page_no, page_size, filter);
    serde_json::to_string(&links).map_err(|err| {
        error!("Failure during creation of json from db columns.\n{err}");
        ChhotoError::ServerError
    })
}

// Make checks and then request the DB to add a new URL entry
type AddLinksReturnType = Result<(Vec<Result<(String, i64), ChhotoError>>, bool), ChhotoError>;
pub(super) fn add_links_helper(
    req: &str,
    db: &mut Connection,
    config: &Config,
    using_public_mode: bool,
    using_cookies: bool,
    batch_allowed: bool,
) -> AddLinksReturnType {
    // Ok : Vec<shortlink, expiry_time>, single_request
    let Ok((single_request, chunks)) =
        serde_json::from_str::<OneOrMany<NewURLRequest>>(req).map(|s| {
            let single = matches!(s, OneOrMany::One(_));
            (single, s.normalize())
        })
    else {
        return Err(ClientError {
            reason: "Invalid request!".to_owned(),
        });
    };
    if chunks.is_empty() {
        return Err(ClientError {
            reason: "An empty array of links was provided!".to_owned(),
        });
    }
    if chunks.len() > 2000 {
        return Err(ClientError {
            reason: "More than 2000 links were provided!".to_owned(),
        });
    }
    if (using_cookies || using_public_mode) && chunks.len() > 1 {
        return Err(ClientError {
            reason: "Batch inserts are only available with API keys.".to_owned(),
        });
    }
    if !batch_allowed && chunks.len() > 1 {
        return Err(InsufficientPermission);
    }

    let allow_capital_letters = config.allow_capital_letters;
    let public_mode_expiry_delay = config.public_mode_expiry_delay;

    let mut output: Vec<_> = (0..chunks.len()).map(|_| Err(ServerError)).collect();
    let (mut with_shortlinks, mut without_shortlinks) = (Vec::new(), Vec::new());
    let clean_req = |mut req: NewURLRequest| {
        // Allow max delay of 5 years
        let exp = req
            .expiry_delay
            .map(|d| d.clamp(0, 157_784_760))
            .filter(|&d| d > 0);
        req.expiry_delay = match (using_public_mode, public_mode_expiry_delay) {
            (true, Some(delay)) => Some(exp.map_or(delay, |d| d.min(delay))),
            _ => exp,
        };
        req.notes = req.notes.filter(|s| !s.is_empty());
        req
    };
    for (i, req) in chunks.into_iter().enumerate() {
        let req = clean_req(req);
        if !is_shortlink_valid(&req.shortlink, allow_capital_letters) {
            output[i] = Err(ClientError {
                reason: "Invalid shortlink!".to_owned(),
            });
        } else if !is_longlink_valid(Some(&req.longlink), &config.allowed_protocols) {
            output[i] = Err(ClientError {
                reason: "Invalid longlink!".to_owned(),
            });
        } else if !is_note_valid(&req.notes) {
            output[i] = Err(ClientError {
                reason: "Invalid notes!".to_owned(),
            });
        } else if req.shortlink.is_empty() {
            without_shortlinks.push((i, req));
        } else {
            with_shortlinks.push((i, req));
        }
    }

    for (i, res) in add_links(with_shortlinks, db, false).0 {
        output[i] = res
    }

    let with_link = |rng: &mut TlsWyRand, mut req: NewURLRequest, retry: bool| {
        req.shortlink = gen_link(
            rng,
            &config.slug_style,
            config.slug_length,
            config.allow_capital_letters,
            retry,
        );
        req
    };
    let mut rng = nanorand::tls_rng();
    let (successful, rejected) = add_links(
        without_shortlinks
            .into_iter()
            .map(|(i, r)| (i, with_link(&mut rng, r, false)))
            .collect(),
        db,
        true,
    );
    for (i, res) in successful {
        if res.is_ok() {
            output[i] = res
        }
    }
    if let Some(rej) = rejected {
        for (i, res) in add_links(
            rej.into_iter()
                .map(|(i, r)| (i, with_link(&mut rng, r, true)))
                .collect(),
            db,
            false,
        )
        .0
        {
            output[i] = res
        }
    }

    if !single_request {
        debug!("Processed a batch of {} requests.", output.len());
    }
    Ok((output, single_request))
}

// Make checks and then request the DB to edit an URL entry
pub(super) fn edit_link_helper(
    req: &str,
    db: &Mutex<Connection>,
    config: &Config,
) -> Result<Option<String>, ChhotoError> {
    let chunks: EditURLRequest;
    if let Ok(json) = serde_json::from_str(req) {
        chunks = json;
    } else {
        return Err(ClientError {
            reason: "Malformed request!".to_owned(),
        });
    }
    if !is_shortlink_valid(&chunks.shortlink, config.allow_capital_letters) {
        return Err(ClientError {
            reason: "Invalid shortlink!".to_owned(),
        });
    } else if !is_longlink_valid(chunks.longlink.as_deref(), &config.allowed_protocols) {
        return Err(ClientError {
            reason: "Invalid longlink!".to_owned(),
        });
    } else if !is_note_valid(&chunks.notes) {
        return Err(ClientError {
            reason: "Invalid notes!".to_owned(),
        });
    }

    let Ok(writer) = db.lock() else {
        error!("{}", crate::DB_MUTEX_ERROR);
        return Err(ServerError);
    };
    let result = database::edit_link(&chunks, &writer);
    match result {
        // Zero rows returned means no updates
        Ok((0, _)) => Err(ClientError {
            reason: "The shortlink was not found, and could not be edited.".to_owned(),
        }),
        Ok((_, shortlink)) => Ok(shortlink),
        Err(()) => Err(ServerError),
    }
}

// Derive origin info for OIDC
pub(super) fn derive_origin_info(connection: &ConnectionInfo) -> (String, String) {
    let (scheme, host) = (connection.scheme(), connection.host());
    let mut origin = String::with_capacity(scheme.len() + host.len() + 16);
    origin.push_str(scheme);
    origin.push_str("://");
    origin.push_str(host);
    let mut callback = origin.clone();
    callback.push_str("/oidc/callback");
    (origin, callback)
}

// Verify OIDC callback data
pub(super) async fn oidc_verify(
    url: RedirectUrl,
    params: OidcCallbackParams,
    oidc: &Mutex<OidcData>,
    custom_claim: &Option<(String, String)>,
) -> Result<(), String> {
    let Some(state) = &params.state else {
        return Err("State check failed.".to_string());
    };

    let (verifier, nonce, http_client, client) = {
        let Ok(mut oidc) = oidc.lock() else {
            error!("{}", crate::OIDC_MUTEX_ERROR);
            return Err("Something went wrong!".to_string());
        };

        let Some((ttl, verifier, nonce)) = oidc.states.remove(state) else {
            return Err("State mismatch.".to_string());
        };

        // Allow 5 minutes TTL when not under load
        if ttl + Duration::from_mins(4) < Timestamp::now() {
            return Err("OIDC login window expired.".to_string());
        }

        (
            verifier,
            nonce,
            oidc.http_client.clone(),
            oidc.oidc_client.clone().set_redirect_uri(url),
        )
    };

    let Some(code) = params.code else {
        error!("Authorization code should be available when state is valid.");
        return Err("Something went wrong!".into());
    };

    let token_response = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|_| "Auth request failed: code")?
        // Set the PKCE code verifier.
        .set_pkce_verifier(verifier)
        .request_async(&http_client)
        .await
        .map_err(|e| {
            eprintln!("OIDC token exchange failed: {e:?}");
            "Auth request failed: PKCE"
        })?;

    let id_token = token_response
        .id_token()
        .ok_or("Server did not return an ID token")?;
    let id_token_verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&id_token_verifier, &nonce)
        .map_err(|_| "Server did not return any claims".to_string())?;
    if let Some(expected_access_token_hash) = claims.access_token_hash() {
        let actual_access_token_hash = (|| -> Result<_, String> {
            let alg = id_token.signing_alg().map_err(|e| e.to_string())?;
            let key = id_token
                .signing_key(&id_token_verifier)
                .map_err(|e| e.to_string())?;

            AccessTokenHash::from_token(token_response.access_token(), alg, key)
                .map_err(|e| e.to_string())
        })()
        .map_err(|_| "Mismatched token".to_string())?;

        if actual_access_token_hash != *expected_access_token_hash {
            return Err("Invalid access token".to_string());
        }
    }

    fn matches_claim(value: &Value, expected: &str) -> bool {
        match value {
            Value::String(s) => s == expected,
            Value::Bool(b) => b.to_string() == expected,
            Value::Number(n) => n.to_string() == expected,
            Value::Array(values) => values.iter().any(|v| matches_claim(v, expected)),
            _ => false,
        }
    }
    if let Some((k, v)) = custom_claim
        && !claims
            .additional_claims()
            .claims
            .get(k)
            .is_some_and(|val| matches_claim(val, v))
    {
        return Err("Custom claim mismatch.".to_string());
    }

    Ok(())
}

// Check if link, and request DB to delete it if exists
pub(super) fn delete_link_helper(
    shortlink: &str,
    db: &Connection,
    allow_capital_letters: bool,
) -> Result<(), ChhotoError> {
    if is_shortlink_valid(shortlink, allow_capital_letters) {
        database::delete_link(shortlink, db)
    } else {
        Err(ClientError {
            reason: "The shortlink is invalid.".to_owned(),
        })
    }
}

// Generate a random link using either adjective-name pair (default) of a slug or a-z, 0-9
fn gen_link(
    rng: &mut TlsWyRand,
    style: &SlugStyle,
    len: usize,
    allow_capital_letters: bool,
    try_longer_slug: bool,
) -> String {
    #[rustfmt::skip]
    static ADJECTIVES: [&str; 108] = ["admiring", "adoring", "affectionate", "agitated", "amazing", "angry", "awesome", "beautiful", 
		"blissful", "bold", "boring", "brave", "busy", "charming", "clever", "compassionate", "competent", "condescending", "confident", "cool", 
		"cranky", "crazy", "dazzling", "determined", "distracted", "dreamy", "eager", "ecstatic", "elastic", "elated", "elegant", "eloquent", "epic", 
		"exciting", "fervent", "festive", "flamboyant", "focused", "friendly", "frosty", "funny", "gallant", "gifted", "goofy", "gracious", 
		"great", "happy", "hardcore", "heuristic", "hopeful", "hungry", "infallible", "inspiring", "intelligent", "interesting", "jolly", 
		"jovial", "keen", "kind", "laughing", "loving", "lucid", "magical", "modest", "musing", "mystifying", "naughty", "nervous", "nice", 
		"nifty", "nostalgic", "objective", "optimistic", "peaceful", "pedantic", "pensive", "practical", "priceless", "quirky", "quizzical", 
		"recursing", "relaxed", "reverent", "romantic", "sad", "serene", "sharp", "silly", "sleepy", "stoic", "strange", "stupefied", "suspicious", 
		"sweet", "tender", "thirsty", "trusting", "unruffled", "upbeat", "vibrant", "vigilant", "vigorous", "wizardly", "wonderful", "xenodochial", 
		"youthful", "zealous", "zen"];
    #[rustfmt::skip]
    static NAMES: [&str; 241] = ["agnesi", "albattani", "allen", "almeida", "antonelli", "archimedes", "ardinghelli", "aryabhata", "austin", 
		"babbage", "banach", "banzai", "bardeen", "bartik", "bassi", "beaver", "bell", "benz", "bhabha", "bhaskara", "black", "blackburn", "blackwell", 
		"bohr", "booth", "borg", "bose", "bouman", "boyd", "brahmagupta", "brattain", "brown", "buck", "burnell", "cannon", "carson", "cartwright", 
		"carver", "cauchy", "cerf", "chandrasekhar", "chaplygin", "chatelet", "chatterjee", "chaum", "chebyshev", "clarke", "cohen", "colden", "cori", 
		"cray", "curie", "curran", "darwin", "davinci", "dewdney", "dhawan", "diffie", "dijkstra", "dirac", "driscoll", "dubinsky", "easley", "edison", 
		"einstein", "elbakyan", "elgamal", "elion", "ellis", "engelbart", "euclid", "euler", "faraday", "feistel", "fermat", "fermi", "feynman", "franklin", 
		"gagarin", "galileo", "galois", "ganguly", "gates", "gauss", "germain", "goldberg", "goldstine", "goldwasser", "golick", "goodall", "gould", "greider", 
		"grothendieck", "haibt", "hamilton", "hardy", "haslett", "hawking", "heisenberg", "hellman", "hermann", "herschel", "hertz", "heyrovsky", "hodgkin", 
		"hofstadter", "hoover", "hopper", "hugle", "hypatia", "ishizaka", "jackson", "jang", "jemison", "jennings", "jepsen", "johnson", "joliot", "jones", 
		"kalam", "kapitsa", "kare", "keldysh", "keller", "kepler", "khayyam", "khorana", "kilby", "kirch", "knuth", "kowalevski", "lalande", "lamarr", 
		"lamport", "leakey", "leavitt", "lederberg", "lehmann", "lewin", "lichterman", "liskov", "lovelace", "lumiere", "mahavira", "margulis", "matsumoto", 
		"maxwell", "mayer", "mccarthy", "mcclintock", "mclaren", "mclean", "mcnulty", "meitner", "mendel", "mendeleev", "meninsky", "merkle", "mestorf", 
		"mirzakhani", "montalcini", "moore", "morse", "moser", "murdock", "napier", "nash", "neumann", "newton", "nightingale", "nobel", "noether", "northcutt", 
		"noyce", "panini", "pare", "pascal", "pasteur", "payne", "perlman", "pike", "poincare", "poitras", "proskuriakova", "ptolemy", "raman", "ramanujan", 
		"rhodes", "ride", "riemann", "ritchie", "robinson", "roentgen", "rosalind", "rubin", "saha", "sammet", "sanderson", "satoshi", "shamir", "shannon", 
		"shaw", "shirley", "shockley", "shtern", "sinoussi", "snyder", "solomon", "spence", "stonebraker", "sutherland", "swanson", "swartz", "swirles", 
		"taussig", "tesla", "tharp", "thompson", "torvalds", "tu", "turing", "varahamihira", "vaughan", "vaughn", "villani", "visvesvaraya", "volhard", 
		"wescoff", "weierstrass", "wilbur", "wiles", "williams", "williamson", "wilson", "wing", "wozniak", "wright", "wu", "yalow", "yonath", "zhukovsky"];

    static CHARS_SMALL: [char; 36] = [
        'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r',
        's', 't', 'u', 'v', 'w', 'x', 'y', 'z', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
    ];
    // uppercase and lowercase characters; exclude ambiguous characters
    static CHARS_CAPITAL: [char; 58] = [
        'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'Q', 'R', 'S', 'T',
        'U', 'V', 'W', 'X', 'Y', 'Z', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'm',
        'n', 'o', 'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', '1', '2', '3', '4', '5',
        '6', '7', '8', '9',
    ];
    static CHARS_NUM: [char; 10] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

    let push_chars = |len: usize, chars: &[char], rng: &mut TlsWyRand, out: &mut String| {
        for _ in 0..len {
            out.push(chars[rng.generate_range(0..chars.len())]);
        }
    };

    match style {
        SlugStyle::Uid => {
            let slug_len = if try_longer_slug { len + 4 } else { len };
            let mut out = String::with_capacity(slug_len);
            if allow_capital_letters {
                push_chars(slug_len, &CHARS_CAPITAL, rng, &mut out);
            } else {
                push_chars(slug_len, &CHARS_SMALL, rng, &mut out);
            }
            out
        }
        SlugStyle::Pair => {
            let adj = ADJECTIVES[rng.generate_range(0..ADJECTIVES.len())];
            let name = NAMES[rng.generate_range(0..NAMES.len())];
            let mut out = String::with_capacity(adj.len() + name.len() + 6);
            out.push_str(adj);
            out.push('-');
            out.push_str(name);
            if try_longer_slug {
                out.push('-');
                push_chars(4, &CHARS_NUM, rng, &mut out);
            }
            out
        }
    }
}

// Redirect with no cache
pub(super) fn oidc_redirect_once(url: &str) -> HttpResponseBuilder {
    HttpResponse::Found()
        .insert_header((LOCATION, url))
        .insert_header((CACHE_CONTROL, "no-store, no-cache, must-revalidate"))
        .take()
}

// Manage and limit OIDC login queue
const SECRETS_MAX_LEN: usize = 512;
pub(super) fn oidc_queue_available(
    secrets: &mut HashMap<String, (Timestamp, PkceCodeVerifier, Nonce)>,
) -> bool {
    if secrets.len() < SECRETS_MAX_LEN {
        return true;
    }
    let now = Timestamp::now();
    secrets.retain(|_, (ttl, _, _)| now < *ttl);
    secrets.len() < SECRETS_MAX_LEN
}

// 404 error page
pub(super) async fn error404(data: web::Data<AppState>) -> impl Responder {
    NamedFile::open([&data.frontend_dir, "/static/404.html"].concat())
        .customize()
        .with_status(StatusCode::NOT_FOUND)
}

// Verify login details
pub(super) async fn verify_login(
    provided_password: String,
    password: Option<Credential>,
    auth: Auth,
    permit: Arc<Semaphore>,
) -> Result<(bool, bool), actix_web::Error> {
    // (bool,  bool) = (authorized, password login enabled)
    (if let Some(password) = password {
        password
            .validate(provided_password, permit)
            .await
            .map(|auth| (auth == ApiKeyPermissions::ALL, true))
    } else {
        Ok((matches!(auth, Auth::NoAuthNeeded), false))
    })
    .map_err(|_| {
        let text = "Error verifying password.";
        warn!("{}", text);
        actix_web::error::ErrorInternalServerError(text)
    })
}
