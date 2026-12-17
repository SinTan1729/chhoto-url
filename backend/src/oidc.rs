// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use jiff::Timestamp;
use log::{error, info, warn};
use openidconnect::{
    AdditionalClaims, Client, ClientId, ClientSecret, EmptyExtraTokenFields, EndpointMaybeSet,
    EndpointNotSet, EndpointSet, IdTokenFields, IssuerUrl, Nonce, PkceCodeVerifier,
    StandardErrorResponse, StandardTokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthPrompt, CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey,
        CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreProviderMetadata,
        CoreRevocableToken, CoreRevocationErrorResponse, CoreTokenIntrospectionResponse,
        CoreTokenType,
    },
    reqwest::{self, Certificate},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, env::var, fs};

use crate::{config::Config, utils::ErrorMessage};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct AppClaims {
    #[serde(flatten)]
    pub(crate) claims: HashMap<String, serde_json::Value>,
}
impl AdditionalClaims for AppClaims {}
type AppIdTokenFields = IdTokenFields<
    AppClaims,
    EmptyExtraTokenFields,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;

type AppTokenResponse = StandardTokenResponse<AppIdTokenFields, CoreTokenType>;
type AppErrorResponse = StandardErrorResponse<CoreErrorResponseType>;

pub(crate) type OidcClient<
    HasAuthUrl = EndpointSet,
    HasDeviceAuthUrl = EndpointNotSet,
    HasIntrospectionUrl = EndpointNotSet,
    HasRevocationUrl = EndpointNotSet,
    HasTokenUrl = EndpointMaybeSet,
    HasUserInfoUrl = EndpointMaybeSet,
    AdditionalClaims = AppClaims,
> = Client<
    AdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    AppErrorResponse,
    AppTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    HasAuthUrl,
    HasDeviceAuthUrl,
    HasIntrospectionUrl,
    HasRevocationUrl,
    HasTokenUrl,
    HasUserInfoUrl,
>;

pub async fn create_oidc_client(
    config: &Config,
) -> Result<(reqwest::Client, OidcClient), ErrorMessage> {
    let error_message = ErrorMessage {
        code: 1,
        message: "Chhoto URL exit due to bad OIDC details!".to_string(),
    };
    let Some(issuer_url) = config.oidc_issuer_url.clone() else {
        return Err(ErrorMessage {
            code: 0,
            message: String::new(),
        });
    };
    let Some(client_id) = config.oidc_client_id.clone() else {
        warn!("OIDC Client ID must be non empty.");
        return Err(error_message);
    };
    let Some(client_secret) = config.oidc_client_secret.clone() else {
        warn!("OIDC Client Secret must be non empty.");
        return Err(error_message);
    };

    match IssuerUrl::new(issuer_url) {
        Ok(issuer_url) => {
            let mut builder =
                reqwest::ClientBuilder::new().redirect(reqwest::redirect::Policy::none());
            if let Some(path) = var("SSL_CERT_FILE")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            {
                match fs::read(&path) {
                    Ok(pem) => match Certificate::from_pem_bundle(&pem) {
                        Ok(certs) if !certs.is_empty() => {
                            for cert in certs {
                                builder = builder.add_root_certificate(cert);
                            }
                            info!("Trusting custom certificates from {path} in OIDC client.");
                        }
                        Ok(_) => warn!("No SSL certificates found in {path}."),
                        Err(e) => warn!("Could not parse SSL certificates from {path}: {e}"),
                    },
                    Err(e) => warn!("Could not read SSL_CERT_FILE at {path}: {e}"),
                }
            }
            let async_http_client = match builder.build() {
                Ok(c) => c,
                Err(e) => {
                    error!("Error building reqwest client for OIDC: {e}");
                    return Err(error_message);
                }
            };

            match CoreProviderMetadata::discover_async(issuer_url, &async_http_client).await {
                Ok(provider_metadata) => {
                    let core_client = OidcClient::from_provider_metadata(
                        provider_metadata,
                        ClientId::new(client_id),
                        Some(ClientSecret::new(client_secret)),
                    );
                    Ok((async_http_client, core_client))
                }
                Err(e) => {
                    error!("Error while creating OIDC client: {e}");
                    Err(error_message)
                }
            }
        }
        Err(e) => {
            error!("Error while processing OIDC issuer url: {e}");
            Err(error_message)
        }
    }
}

pub(crate) struct OidcData {
    pub(crate) http_client: reqwest::Client,
    pub(crate) oidc_client: OidcClient,
    pub(crate) states: HashMap<String, (Timestamp, PkceCodeVerifier, Nonce)>,
}
