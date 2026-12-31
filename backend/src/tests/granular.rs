// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use actix_web::{body::to_bytes, test};

use crate::{auth::Credential, tests::utils};

use super::utils::*;

// Keys for tests
const KEY_1: &str =
    "6CINaYY56O2Fx05eL3CT4-4Mr7y2vUSCnnnCaWcpS90KzBpwc2JOHiHyvqiOubo84b_6onFZJV6puntxoc5bFA";
const KEY_2: &str =
    "ttswzITJ1v9wZCFfYKIsOw7VTEeyaQEF0Ocb9LfYPgC0cq_DQOFdYdvWh688O48-QcSKqiC8JNvyG-4IarPxsA";
const HASH_1: &str =
    "sROShvFYRG-KmXWBfktkp-OLZEqgaQy3Pb34pp4fjYWy5PWcxaufVpE8nyYvwQZYMZ_BEfaIZ6NEq4SS2kozJQ";
const HASH_2: &str =
    "haSXpVte4gwoluisZ7IOnF77pLFQ84uEV0mT6s7zkV1bFTAwhEs3qghjMJqc_FrkGR6lISRxHdoJVo5XSwAVrA";

#[test]
async fn granular_access_whoami() {
    let test = "granular_access_whoami";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":config,create;", HASH_2, ":read,list"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    let data = [
        (
            KEY_1,
            concat!(
                r#"{"admin":false,"permissions":{"create":true,"read":false,"list":false,"#,
                r#""config":true,"edit":false,"batch":false,"delete":false},"public_mode_enabled":false,"#,
                r#""password_enabled":true,"oidc_enabled":false}"#,
            ),
        ),
        (
            KEY_2,
            concat!(
                r#"{"admin":false,"permissions":{"create":false,"read":true,"list":true,"#,
                r#""config":false,"edit":false,"batch":false,"delete":false},"public_mode_enabled":false,"#,
                r#""password_enabled":true,"oidc_enabled":false}"#,
            ),
        ),
    ];

    for (k, d) in data {
        let req = test::TestRequest::get()
            .uri("/api/whoami")
            .insert_header(("Accept", "application/json"))
            .insert_header(("X-API-Key", k))
            .to_request();
        let resp = test::call_service(&app, req).await;
        let body = to_bytes(resp.into_body()).await.unwrap();
        assert_eq!(body, d);
    }
}

#[test]
async fn granular_access_create() {
    let test = "granular_access_create";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":list,delete;", HASH_2, ":create;"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    for (k, s) in [(KEY_1, 401), (KEY_2, 200)] {
        let (status, _) =
            utils::add_link(&app, &Credential::Plain(k.to_string()), "test1", 0, "").await;
        assert_eq!(status, s);
    }
}

#[test]
async fn granular_access_batch_create() {
    let test = "granular_access_batch_create";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":create;", HASH_2, ":create,batch;"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    for (k, s) in [(KEY_1, 401), (KEY_2, 200)] {
        let req = test::TestRequest::post()
            .uri("/api/new")
            .insert_header((API_HEADER, k))
            .set_payload(
                r#"[{"shortlink":"test1","longlink":"https://example.com/test1"},
        {"shortlink":"test2","longlink":"https://example.com/test2"},
        {"longlink":"https://example.com/test2", "expiry_delay": 10},
        {"shortlink":"test1","longlink":"https://example.com/test3"}]"#,
            )
            .to_request();
        let resp = test::call_service(&app, req).await;
        let status = resp.status();
        assert_eq!(status, s);
    }
}

#[test]
async fn granular_access_edit() {
    let test = "granular_access_edit";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":list,edit;", HASH_2, ":create"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    let (status, _) =
        utils::add_link(&app, &Credential::Plain(KEY_2.to_string()), "test1", 0, "").await;
    assert_eq!(status, 200);

    for (k, s) in [(KEY_1, 201), (KEY_2, 401)] {
        let status = utils::edit_link(
            &app,
            &Credential::Plain(k.to_string()),
            "test1",
            true,
            true,
            None,
            None,
        )
        .await;
        assert_eq!(status, s);
    }
}

#[test]
async fn granular_access_list() {
    let test = "granular_access_list";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":list,config;", HASH_2, ":create"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    let (status, _) =
        utils::add_link(&app, &Credential::Plain(KEY_2.to_string()), "test1", 0, "").await;
    assert_eq!(status, 200);

    for (k, s) in [(KEY_1, 200), (KEY_2, 401)] {
        let (status, _) = utils::getall(&app, &Credential::Plain(k.to_string()), "").await;
        assert_eq!(status, s)
    }
}

#[test]
async fn granular_access_delete() {
    let test = "granular_access_delete";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":create,config;", HASH_2, ":list,delete"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    let (status, _) =
        utils::add_link(&app, &Credential::Plain(KEY_1.to_string()), "test1", 0, "").await;
    assert_eq!(status, 200);

    for (k, s) in [(KEY_1, 401), (KEY_2, 200)] {
        let req = test::TestRequest::delete()
            .uri("/api/del/test1")
            .insert_header(("X-API-Key", k))
            .to_request();
        let resp = test::call_service(&app, req).await;
        let status = resp.status();
        assert_eq!(status, s);
    }
}

#[test]
async fn granular_access_read() {
    let test = "granular_access_read";
    let mut conf = default_config(test);
    let keys = [HASH_1, ":create,config;", HASH_2, ":read,delete"].join("");
    conf.api_keys = Credential::parse(keys, &Some("SHA512".to_string()), "API Key").ok();
    let (_tempdir, app) = create_app(&conf, test).await;

    let (status, _) =
        utils::add_link(&app, &Credential::Plain(KEY_1.to_string()), "test1", 0, "").await;
    assert_eq!(status, 200);

    for (k, s) in [(KEY_1, 401), (KEY_2, 200)] {
        let (status, _) = utils::expand(&app, &Credential::Plain(k.to_string()), "test1").await;
        assert_eq!(status, s);
    }
}
