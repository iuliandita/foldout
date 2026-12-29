use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::Response,
    routing::get,
};
use http_body_util::BodyExt;
use libraryd::{
    app,
    search::selection::SelectionRepository,
    settings::{EncryptionKey, Settings},
    store::sqlite::SqliteStore,
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    credential: Option<&str>,
    body: Value,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(credential) = credential {
        request = if credential.starts_with("key_") {
            request.header(header::AUTHORIZATION, format!("Bearer {credential}"))
        } else {
            request
                .header(header::COOKIE, credential)
                .header(header::ORIGIN, "http://127.0.0.1:8787")
        };
    }
    app.clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn json(response: Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn catalog_http_creates_all_content_types_and_enforces_access_and_cursors() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let app = app::router(SqliteStore::open(directory.path()).await.unwrap());
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    assert_eq!(setup.status(), StatusCode::CREATED);
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let mut comic_ids = Vec::new();
    for (content_type, title) in [
        ("comic", "Alpha"),
        ("comic", "Beta"),
        ("manga", "Manga"),
        ("magazine", "Magazine"),
    ] {
        let response = request(&app, "POST", "/api/v1/publications", Some(&session), json!({"content_type":content_type,"title":title,"run_label":"run","known_unit_count":0})).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = json(response).await;
        if content_type == "comic" {
            comic_ids.push(created["id"].as_str().unwrap().to_owned());
        }
    }

    let first = request(
        &app,
        "GET",
        "/api/v1/publications?kind=comic&limit=1",
        Some(&session),
        json!(null),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first = json(first).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = request(
        &app,
        "GET",
        &format!("/api/v1/publications?kind=comic&limit=1&cursor={cursor}"),
        Some(&session),
        json!(null),
    )
    .await;
    let second = json(second).await;
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);

    let key = request(
        &app,
        "POST",
        "/api/v1/auth/keys",
        Some(&session),
        json!({"name":"reader","scope":"read"}),
    )
    .await;
    assert_eq!(key.status(), StatusCode::CREATED);
    let key = json(key).await["secret"].as_str().unwrap().to_owned();
    let link =
        json!({"provider":"comicvine","external_id":"4050-123","publication_id":comic_ids[0]});
    for (credential, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(key.as_str()), StatusCode::FORBIDDEN),
        (Some(session.as_str()), StatusCode::CREATED),
        (Some(session.as_str()), StatusCode::CONFLICT),
    ] {
        assert_eq!(
            request(
                &app,
                "POST",
                "/api/v1/provider-links",
                credential,
                link.clone()
            )
            .await
            .status(),
            expected
        );
    }
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/provider-links",
            Some(&session),
            json!({"provider":"comicvine","external_id":"4050-124"})
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&app, "GET", "/api/v1/publications", Some(&key), json!(null))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/publications",
            Some(&key),
            json!({"content_type":"comic","title":"Denied"})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let patched = request(
        &app,
        "PATCH",
        &format!("/api/v1/publications/{}", comic_ids[0]),
        Some(&session),
        json!({"run_label":null,"known_unit_count":null}),
    )
    .await;
    assert_eq!(patched.status(), StatusCode::OK);
    let patched = json(patched).await;
    assert!(patched["run_label"].is_null() && patched["known_unit_count"].is_null());
    assert_eq!(
        request(
            &app,
            "GET",
            "/api/v1/publications/missing",
            Some(&session),
            json!(null)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn catalog_http_updates_editions_and_units() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let app = app::router(SqliteStore::open(directory.path()).await.unwrap());
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    assert_eq!(setup.status(), StatusCode::CREATED);
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let response = request(
        &app,
        "POST",
        "/api/v1/auth/keys",
        Some(&session),
        json!({"name":"reader","scope":"read"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let key = json(response).await["secret"].as_str().unwrap().to_owned();
    let response = request(
        &app,
        "POST",
        "/api/v1/publications",
        Some(&session),
        json!({"content_type":"comic","title":"Mutable"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let publication = json(response).await;
    let response = request(&app, "POST", "/api/v1/editions", Some(&session), json!({"publication_id":publication["id"],"language":"en","region":"GB","publisher":"Press"})).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let edition = json(response).await;
    let response = request(&app, "POST", "/api/v1/units", Some(&session), json!({"edition_id":edition["id"],"label":"1","kind":"issue","sort_key":"001","date":"2024"})).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let unit = json(response).await;
    let edition_path = format!("/api/v1/editions/{}", edition["id"].as_str().unwrap());
    assert_eq!(
        request(&app, "PATCH", &edition_path, None, json!({"language":"de"}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            "PATCH",
            &edition_path,
            Some(&key),
            json!({"language":"de"})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &app,
        "PATCH",
        &edition_path,
        Some(&session),
        json!({"language":"de","region":null}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let changed = json(response).await;
    assert_eq!(changed["publication_id"], publication["id"]);
    assert_eq!(changed["publisher"], "Press");
    assert_eq!(changed["language_locked"], true);
    assert_eq!(changed["region_locked"], true);
    assert_eq!(changed["publisher_locked"], false);
    let unit_path = format!("/api/v1/units/{}", unit["id"].as_str().unwrap());
    let response = request(
        &app,
        "PATCH",
        &unit_path,
        Some(&session),
        json!({"label":"2","kind":"volume","sort_key":null,"date":"2024-02-29"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let changed = json(response).await;
    assert_eq!(changed["edition_id"], edition["id"]);
    assert_eq!(changed["date_precision"], "day");
    assert_eq!(changed["sort_key_locked"], true);
    assert_eq!(changed["date_locked"], true);
    for (path, body, expected) in [
        (
            edition_path.as_str(),
            json!({"language":null}),
            StatusCode::BAD_REQUEST,
        ),
        (
            unit_path.as_str(),
            json!({"date":"2024-02-30"}),
            StatusCode::BAD_REQUEST,
        ),
        ("/api/v1/units/missing", json!({}), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            request(&app, "PATCH", path, Some(&session), body)
                .await
                .status(),
            expected
        );
    }
}

#[tokio::test]
async fn catalog_search_http_filters_literal_queries_and_preserves_read_authorization() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let app = app::router(SqliteStore::open(directory.path()).await.unwrap());
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    assert_eq!(setup.status(), StatusCode::CREATED);
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let key = request(
        &app,
        "POST",
        "/api/v1/auth/keys",
        Some(&session),
        json!({"name":"lookup","scope":"read"}),
    )
    .await;
    assert_eq!(key.status(), StatusCode::CREATED);
    let key = json(key).await["secret"].as_str().unwrap().to_owned();
    let mut publications = Vec::new();
    for (kind, title, run) in [
        ("comic", "Same", "100%_\\"),
        ("comic", "Same", "second 100%_\\"),
        ("manga", "Same", "100%_\\"),
        ("comic", "Other", "100xx"),
    ] {
        let response = request(
            &app,
            "POST",
            "/api/v1/publications",
            Some(&session),
            json!({"content_type":kind,"title":title,"run_label":run}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        publications.push(json(response).await["id"].as_str().unwrap().to_owned());
    }
    let path = "/api/v1/publications?kind=comic&limit=1&q=100%25_%5C";
    assert_eq!(
        request(&app, "GET", path, None, json!(null)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let response = request(&app, "GET", path, Some(&key), json!(null)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let first = json(response).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap();
    let response = request(
        &app,
        "GET",
        &format!("{path}&cursor={cursor}"),
        Some(&key),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let second = json(response).await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    assert!(second["next_cursor"].is_null());
    for suffix in ["q=Same&kind=comic", "q=100%25_%5C&kind=manga", "kind=comic"] {
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/api/v1/publications?{suffix}&cursor={cursor}"),
                Some(&key),
                json!(null)
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let response = request(
        &app,
        "GET",
        "/api/v1/publications?q=%20sAmE%20",
        Some(&key),
        json!(null),
    )
    .await;
    assert_eq!(json(response).await["items"].as_array().unwrap().len(), 3);
    let edition = request(&app, "POST", "/api/v1/editions", Some(&session), json!({"publication_id":publications[0],"language":"en","region":"GB","publisher":"Press%_\\"})).await;
    assert_eq!(edition.status(), StatusCode::CREATED);
    let edition = json(edition).await["id"].as_str().unwrap().to_owned();
    for label in ["12.5%_\\", "12x5xxx"] {
        let response = request(
            &app,
            "POST",
            "/api/v1/units",
            Some(&session),
            json!({"edition_id":edition,"label":label,"kind":"issue"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let editions_path = format!("/api/v1/publications/{}/editions", publications[0]);
    let units_path = format!("/api/v1/editions/{edition}/units");
    for (path, q, count) in [
        (&editions_path, "press%25_%5C", 1),
        (&editions_path, "gB", 1),
        (&editions_path, "EN", 1),
        (&units_path, "12.5%25_%5C", 1),
        (&units_path, "missing", 0),
    ] {
        let response = request(
            &app,
            "GET",
            &format!("{path}?q={q}"),
            Some(&key),
            json!(null),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json(response).await["items"].as_array().unwrap().len(),
            count
        );
        assert_eq!(
            request(&app, "GET", &format!("{path}?q={q}"), None, json!(null))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for path in ["/api/v1/publications", &editions_path, &units_path] {
        for q in ["x".repeat(257), "%00".into(), "%0A".into()] {
            let response = request(
                &app,
                "GET",
                &format!("{path}?q={q}"),
                Some(&key),
                json!(null),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
    }
}

#[tokio::test]
async fn catalog_http_sorts_filters_availability_and_unit_kind() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let store = SqliteStore::open(directory.path()).await.unwrap();
    let app = app::router(store.clone());
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut ids = Vec::new();
    for (title, created_at) in [("Alpha", 100), ("Beta", 300), ("Gamma", 200)] {
        let response = request(
            &app,
            "POST",
            "/api/v1/publications",
            Some(&session),
            json!({"content_type":"comic","title":title}),
        )
        .await;
        let id = json(response).await["id"].as_str().unwrap().to_owned();
        let mut tx = store.begin_write().await.unwrap();
        sqlx::query("UPDATE publications SET created_at = ? WHERE id = ?")
            .bind(created_at)
            .bind(&id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        ids.push(id);
    }
    let first = json(
        request(
            &app,
            "GET",
            "/api/v1/publications?sort=recently_added&limit=2",
            Some(&session),
            json!(null),
        )
        .await,
    )
    .await;
    assert_eq!(first["items"][0]["id"], json!(ids[1]));
    assert_eq!(first["items"][1]["id"], json!(ids[2]));
    let cursor = first["next_cursor"].as_str().unwrap();
    let rest = json(
        request(
            &app,
            "GET",
            &format!("/api/v1/publications?sort=recently_added&limit=2&cursor={cursor}"),
            Some(&session),
            json!(null),
        )
        .await,
    )
    .await;
    assert_eq!(rest["items"][0]["id"], json!(ids[0]));
    assert!(rest["next_cursor"].is_null());
    for path in [
        format!("/api/v1/publications?limit=2&cursor={cursor}"),
        format!("/api/v1/publications?sort=title&limit=2&cursor={cursor}"),
        "/api/v1/publications?sort=newest".into(),
        "/api/v1/publications?availability=some".into(),
    ] {
        let response = request(&app, "GET", &path, Some(&session), json!(null)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    for (availability, count) in [("has_files", 0), ("no_files", 3), ("all", 3)] {
        let page = json(
            request(
                &app,
                "GET",
                &format!("/api/v1/publications?availability={availability}"),
                Some(&session),
                json!(null),
            )
            .await,
        )
        .await;
        assert_eq!(
            page["items"].as_array().unwrap().len(),
            count,
            "{availability}"
        );
    }
    let edition = json(
        request(
            &app,
            "POST",
            "/api/v1/editions",
            Some(&session),
            json!({"publication_id":ids[0],"language":"en"}),
        )
        .await,
    )
    .await;
    let edition = edition["id"].as_str().unwrap();
    for (label, kind) in [("1", "issue"), ("2", "volume"), ("3", "issue")] {
        let response = request(
            &app,
            "POST",
            "/api/v1/units",
            Some(&session),
            json!({"edition_id":edition,"label":label,"kind":kind}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let first = json(
        request(
            &app,
            "GET",
            &format!("/api/v1/editions/{edition}/units?kind=issue&limit=1"),
            Some(&session),
            json!(null),
        )
        .await,
    )
    .await;
    assert_eq!(first["items"][0]["label"], "1");
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = json(
        request(
            &app,
            "GET",
            &format!("/api/v1/editions/{edition}/units?kind=issue&limit=1&cursor={cursor}"),
            Some(&session),
            json!(null),
        )
        .await,
    )
    .await;
    assert_eq!(second["items"][0]["label"], "3");
    assert!(second["next_cursor"].is_null());
    for path in [
        format!("/api/v1/editions/{edition}/units?limit=1&cursor={cursor}"),
        format!("/api/v1/editions/{edition}/units?kind=comic"),
    ] {
        let response = request(&app, "GET", &path, Some(&session), json!(null)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn catalog_deletes_enforce_scope_and_preserve_dependencies() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let store = SqliteStore::open(directory.path()).await.unwrap();
    let app = app::router(store.clone());
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let key = json(
        request(
            &app,
            "POST",
            "/api/v1/auth/keys",
            Some(&session),
            json!({"name":"reader","scope":"read"}),
        )
        .await,
    )
    .await["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let original = directory.path().join("original.cbz");
    std::fs::write(&original, b"library original").unwrap();
    let mut tx = store.begin_write().await.unwrap();
    sqlx::query("INSERT INTO library_files(id,path,format,signature,size_bytes) VALUES ('f',?,'cbz','x',16)")
        .bind(original.to_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO publications(id,content_type,title,sort_title,created_at) VALUES ('p','comic','p','p',0)",
        "INSERT INTO editions(id,publication_id,language) VALUES ('e','p','en')",
        "INSERT INTO units(id,edition_id,label,kind) VALUES ('u','e','1','issue')",
        "INSERT INTO editions(id,publication_id,language) VALUES ('empty-e','p','en')",
        "INSERT INTO units(id,edition_id,label,kind) VALUES ('empty-u','empty-e','2','issue')",
        "INSERT INTO provider_links(id,provider,external_id,edition_id) VALUES ('l','x','x','e')",
        "INSERT INTO file_coverage(library_file_id,unit_id,evidence) VALUES ('f','u','user_confirmed')",
        "INSERT INTO integrations(id,kind,label,base_url,enabled,options,secret_version,secret_nonce,secret_ciphertext) VALUES ('i','prowlarr','i','http://localhost',0,'{}',1,zeroblob(24),zeroblob(28))",
        "INSERT INTO monitors(id,owner,unit_id,integration_id,content_type,query,interval_seconds,selection_policy,enabled,next_run,last_state) VALUES ('m','owner','u','i','comic','q',900,'review_only',0,0,'disabled')",
        "INSERT INTO provider_links(id,provider,external_id,unit_id) VALUES ('lu','x','unit','u')",
        "INSERT INTO library_roots(id,label,path) VALUES ('root','root','/fixture')",
        "INSERT INTO scan_entries(id,root_id,relative_path,state) VALUES ('entry','root','file','skipped')",
        "INSERT INTO import_previews(id,entry_id,unit_id,signature,source_size,source_mtime_ns,state,created_at) VALUES ('preview','entry','u','x',1,1,'pending',0)",
        "INSERT INTO import_operations(id,source_root,destination_root,destination_relative,destination_path,unit_id,request_json,identity_json,phase) VALUES ('import','root','root','destination','/fixture/destination','u','{}','{}','planned')",
        "INSERT INTO release_selection_policies(id,owner,unit_id,revision,mode,fingerprint) VALUES ('policy','owner','u',1,'review_only',printf('%064d',0))",
        "INSERT INTO release_assessments(id,owner,unit_id,release_handle,integration_id,source_fingerprint,indexer_id,guid_digest,content_type,protocol,policy_id,policy_fingerprint,target_fingerprint,evidence_fingerprint,evidence_json,reasons_json,eligibility,created_at,expires_at) VALUES ('assessment','owner','u','r','i',printf('%064d',0),1,printf('%064d',0),'comic','usenet','policy',printf('%064d',0),printf('%064d',0),printf('%064d',0),'{}','[]','unknown',0,1)",
        "INSERT INTO direct_selections(handle,owner,integration_id,source_fingerprint,post_path) VALUES ('direct','owner','i','x','/post')",
        "INSERT INTO direct_acquisitions(id,owner,idempotency_key,request_fingerprint,link_handle,unit_id,download_root_id,destination_root_id,destination_relative,import_id,state,canceled_at) VALUES ('direct-run','owner','direct','x','direct','u','root','root','other','other','canceled',1)",
        "INSERT INTO jobs(id,kind,scope,payload,payload_fingerprint,state,created_at,updated_at) VALUES ('j','acquisition.intent','x','{}','x','completed',0,0)",
        "INSERT INTO acquisition_intents(id,caller,idempotency_key,request,request_fingerprint,job_id,created_at) VALUES ('a','owner','a','{\"unit_id\":\"u\"}','x','j',0)",
        "INSERT INTO search_releases(handle,owner,integration_id,source_fingerprint,indexer_id,guid_digest,content_type,protocol,query,search_offset,search_limit,expires_at) VALUES ('r','owner','i','x',1,'x','comic','usenet','q',0,1,1)",
        "INSERT INTO acquisition_runs(id,release_handle,client_id,client_fingerprint,client_kind,category,unit_id,state) VALUES ('a','r','i','x','sabnzbd','x','u','completed')",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    for path in [
        "/api/v1/provider-links/l",
        "/api/v1/editions/e",
        "/api/v1/units/u",
    ] {
        assert_eq!(
            request(&app, "DELETE", path, None, json!(null))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, "DELETE", path, Some(&key), json!(null))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &app,
                "DELETE",
                &format!("{path}-missing"),
                Some(&session),
                json!(null)
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
    }
    let no_origin = Request::builder()
        .method("DELETE")
        .uri("/api/v1/provider-links/l")
        .header(header::COOKIE, &session)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(no_origin).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &app,
        "DELETE",
        "/api/v1/editions/e",
        Some(&session),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let message = json(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("units: 1") && message.contains("provider_links: 1"));
    let response = request(
        &app,
        "DELETE",
        "/api/v1/units/u",
        Some(&session),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let message = json(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    for kind in [
        "file_coverage: 1",
        "monitors: 1",
        "acquisition_runs: 1",
        "provider_links: 1",
        "import_previews: 1",
        "import_operations: 1",
        "direct_acquisitions: 1",
        "release_assessments: 1",
    ] {
        assert!(message.contains(kind), "{message}");
    }
    assert!(!message.contains("release_selection_policies"), "{message}");
    for table in [
        "units",
        "editions",
        "file_coverage",
        "library_files",
        "monitors",
        "import_previews",
        "import_operations",
        "acquisition_intents",
        "acquisition_runs",
        "direct_acquisitions",
        "release_selection_policies",
        "release_assessments",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(store.reader())
                .await
                .unwrap();
        assert_eq!(
            count,
            if table == "units" || table == "editions" {
                2
            } else {
                1
            },
            "{table}"
        );
    }
    for path in ["/api/v1/units/empty-u", "/api/v1/editions/empty-e"] {
        assert_eq!(
            request(&app, "DELETE", path, Some(&session), json!(null))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        request(
            &app,
            "DELETE",
            "/api/v1/provider-links/l",
            Some(&session),
            json!(null)
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(std::fs::read(original).unwrap(), b"library original");
}

#[tokio::test]
async fn unit_can_be_deleted_after_a_search_with_no_results() {
    let directory = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let store = SqliteStore::open(directory.path()).await.unwrap();
    let unit_id = uuid::Uuid::new_v4().to_string();
    let other_unit_id = uuid::Uuid::new_v4().to_string();
    let mut tx = store.begin_write().await.unwrap();
    sqlx::raw_sql("INSERT INTO publications(id,content_type,title,sort_title,created_at) VALUES ('p','comic','Comic','Comic',0); INSERT INTO editions(id,publication_id,language) VALUES ('e','p','en')")
        .execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO units(id,edition_id,label,kind) VALUES (?,'e','1','issue'), (?,'e','2','issue')")
        .bind(&unit_id)
        .bind(&other_unit_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    SelectionRepository::new(store.clone())
        .current_or_default_policy("other-owner", &other_unit_id)
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/", listener.local_addr().unwrap());
    let fixture = Router::new().route(
        "/7/api",
        get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
            match params["t"].as_str() {
                "caps" => r#"<caps><limits max="100"/><searching><search available="yes" supportedParams="q"/></searching><categories><category id="7030"/></categories></caps>"#,
                "search" => r#"<rss xmlns:newznab="http://www.newzbin.com/DTD/2010/feeds/attributes/"><channel><newznab:response offset="0" total="0"/></channel></rss>"#,
                _ => panic!("unexpected fixture request"),
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
    let settings = Settings::new(
        store.clone(),
        EncryptionKey::load_or_create(directory.path())
            .await
            .unwrap(),
    );
    let integration = settings.create(serde_json::from_value(json!({
        "kind":"prowlarr","label":"fixture","base_url":base_url,"enabled":true,
        "api_key":"fixture-key","options":{"indexer_id":7,"protocol":"usenet","categories":{"comics":[7030]}}
    })).unwrap()).await.unwrap();
    let app = app::router_with_settings(store.clone(), "http://127.0.0.1:8787", settings);
    let setup = request(
        &app,
        "POST",
        "/api/v1/auth/setup",
        None,
        json!({"username":"owner","password":"correct horse battery staple"}),
    )
    .await;
    assert_eq!(setup.status(), StatusCode::CREATED);
    let session = setup.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let search = request(
        &app, "POST", "/api/v1/search/releases", Some(session),
        json!({"integration_id":integration.id,"content_type":"comic","query":"Comic #1","unit_id":unit_id}),
    ).await;
    server.abort();
    let status = search.status();
    let body = json(search).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["releases"], json!([]));
    let policies = async |unit_id: &str| {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM release_selection_policies WHERE unit_id = ?",
        )
        .bind(unit_id)
        .fetch_one(store.reader())
        .await
        .unwrap()
    };
    assert_eq!(policies(&unit_id).await, 1);

    let path = format!("/api/v1/units/{unit_id}");
    let response = request(&app, "DELETE", &path, Some(session), json!(null)).await;
    if response.status() != StatusCode::NO_CONTENT {
        let status = response.status();
        panic!("delete returned {status}: {}", json(response).await);
    }
    assert_eq!(policies(&unit_id).await, 0);
    assert_eq!(policies(&other_unit_id).await, 1);
    assert_eq!(
        request(&app, "DELETE", &path, Some(session), json!(null))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}
