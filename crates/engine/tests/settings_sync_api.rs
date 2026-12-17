//! Semantics of the in-memory sync server, which later tasks use as their stand-in for the real one.

use otherlook_engine::settings_sync::api::*;
use otherlook_engine::settings_sync::crypto::Kdf;
use otherlook_engine::settings_sync::fake::FakeSyncServer;

const EMAIL: &str = "alex-hash";
const KEY: &str = "owr_test_AAAAAAAAAAAAAAAA";

fn create_req(email: &str, auth: &[u8], licence: &str) -> CreateSpace {
    CreateSpace {
        email_hash: email.into(),
        auth_key: auth.to_vec(),
        recovery_auth_key: b"rec-auth".to_vec(),
        wrapped_key_pass: b"wrapped-pass".to_vec(),
        wrapped_key_recovery: b"wrapped-rec".to_vec(),
        kdf: Kdf::default(),
        device_label: "Alex laptop".into(),
        licence_key: licence.into(),
    }
}

fn change(id: &str, base_seq: i64, blob: &[u8]) -> Change {
    Change { id: id.into(), base_seq, blob: blob.to_vec() }
}

async fn setup() -> (FakeSyncServer, Session) {
    let server = FakeSyncServer::new();
    server.add_licence(KEY, 1);
    let session = server.create_space(&create_req(EMAIL, b"auth", KEY)).await.unwrap();
    (server, session)
}

#[tokio::test]
async fn create_then_sign_in() {
    let (server, _) = setup().await;
    let signed = server.sign_in(EMAIL, b"auth", "Alex phone").await.unwrap();
    assert_eq!(signed.wrapped_key_pass, b"wrapped-pass");
    assert_eq!(signed.status.state, SpaceState::Active);
    assert_eq!(signed.status.licence.key_hint.as_deref(), Some("AAAA"));
    assert_eq!(server.sign_in(EMAIL, b"nope", "x").await.unwrap_err(), SyncError::BadCredentials);
    assert_eq!(server.sign_in("sam-hash", b"auth", "x").await.unwrap_err(), SyncError::BadCredentials);
}

#[tokio::test]
async fn create_twice_is_exists() {
    let (server, _) = setup().await;
    server.add_licence("owr_test_BBBB", 1);
    let err = server.create_space(&create_req(EMAIL, b"auth", "owr_test_BBBB")).await.unwrap_err();
    assert_eq!(err, SyncError::Exists);
}

#[tokio::test]
async fn licence_codes() {
    let server = FakeSyncServer::new();
    let err = server.create_space(&create_req(EMAIL, b"a", "owr_test_ZZZZ")).await.unwrap_err();
    assert_eq!(err, SyncError::Licence("licence_inactive".into()));

    server.add_licence(KEY, 1);
    server.create_space(&create_req(EMAIL, b"a", KEY)).await.unwrap();
    let err = server.create_space(&create_req("sam-hash", b"b", KEY)).await.unwrap_err();
    assert_eq!(err, SyncError::Licence("licence_seats_full".into()));
}

#[tokio::test]
async fn unlink_frees_a_seat_and_link_takes_it() {
    let (server, first) = setup().await;
    server.unlink_licence(&first.session_token).await.unwrap();
    assert!(!server.status(&first.session_token).await.unwrap().licence.linked);

    server.add_licence("owr_test_BBBB", 1);
    let other = server.create_space(&create_req("sam-hash", b"b", "owr_test_BBBB")).await.unwrap();
    let st = server.link_licence(&other.session_token, KEY).await.unwrap();
    assert!(st.licence.linked);
    // The seat is now taken, so the first space cannot take it back.
    let err = server.link_licence(&first.session_token, KEY).await.unwrap_err();
    assert_eq!(err, SyncError::Licence("licence_seats_full".into()));
    let err = server.link_licence(&first.session_token, "owr_test_NOPE").await.unwrap_err();
    assert_eq!(err, SyncError::Licence("licence_inactive".into()));
}

#[tokio::test]
async fn push_pull_and_conflicts() {
    let (server, s) = setup().await;
    let t = &s.session_token;
    let r = server.push(t, "otherlook", vec![change("a", 0, b"one")]).await.unwrap();
    assert_eq!(r.applied, vec![("a".to_string(), 1)]);
    assert!(r.conflicts.is_empty());
    assert_eq!(r.max_seq, 1);

    // Pushing again as if new is a conflict that returns the current version.
    let r = server.push(t, "otherlook", vec![change("a", 0, b"two")]).await.unwrap();
    assert!(r.applied.is_empty());
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.conflicts[0].seq, 1);
    assert_eq!(r.conflicts[0].blob, b"one");

    // A stale or future baseSeq conflicts too; the right one applies.
    let r = server.push(t, "otherlook", vec![change("a", 5, b"x")]).await.unwrap();
    assert_eq!(r.conflicts.len(), 1);
    let r = server.push(t, "otherlook", vec![change("a", 1, b"two")]).await.unwrap();
    assert_eq!(r.applied, vec![("a".to_string(), 2)]);

    let page = server.pull(t, "otherlook", 0, 500).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].blob, b"two");
    assert_eq!(page.max_seq, 2);
    assert!(!page.more);
    assert!(server.pull(t, "otherlook", 2, 500).await.unwrap().items.is_empty());
}

#[tokio::test]
async fn each_change_applies_on_its_own() {
    let (server, s) = setup().await;
    let t = &s.session_token;
    server.push(t, "otherlook", vec![change("a", 0, b"1")]).await.unwrap();
    let r = server
        .push(t, "otherlook", vec![change("a", 0, b"stale"), change("b", 0, b"fresh")])
        .await
        .unwrap();
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(r.applied, vec![("b".to_string(), 2)]);
}

#[tokio::test]
async fn seq_is_shared_across_apps_and_pull_pages() {
    let (server, s) = setup().await;
    let t = &s.session_token;
    server.push(t, "otherlook", vec![change("a", 0, b"1")]).await.unwrap();
    let r = server.push(t, "othercad", vec![change("a", 0, b"1")]).await.unwrap();
    assert_eq!(r.applied, vec![("a".to_string(), 2)], "same id in another app is a different item");
    server
        .push(t, "otherlook", vec![change("b", 0, b"1"), change("c", 0, b"1"), change("d", 0, b"1")])
        .await
        .unwrap();

    let p1 = server.pull(t, "otherlook", 0, 2).await.unwrap();
    assert_eq!(p1.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert!(p1.more);
    let p2 = server.pull(t, "otherlook", p1.max_seq, 2).await.unwrap();
    assert_eq!(p2.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["c", "d"]);
    assert!(!p2.more);
    assert_eq!(server.raw_items("othercad").len(), 1);
}

#[tokio::test]
async fn lapsed_and_paused_are_read_only_for_push() {
    let (server, s) = setup().await;
    let t = &s.session_token;
    server.push(t, "otherlook", vec![change("a", 0, b"1")]).await.unwrap();
    for state in [SpaceState::Lapsed, SpaceState::Paused] {
        server.set_state(state);
        let err = server.push(t, "otherlook", vec![change("b", 0, b"1")]).await.unwrap_err();
        assert_eq!(err, SyncError::ReadOnly);
        assert_eq!(server.pull(t, "otherlook", 0, 500).await.unwrap().items.len(), 1);
        assert_eq!(server.status(t).await.unwrap().state, state);
    }
    server.set_state(SpaceState::Active);
    server.push(t, "otherlook", vec![change("b", 0, b"1")]).await.unwrap();
}

#[tokio::test]
async fn bad_tokens_and_revoked_sessions() {
    let (server, s) = setup().await;
    assert_eq!(server.status("bogus").await.unwrap_err(), SyncError::SessionInvalid);
    assert_eq!(server.pull("bogus", "otherlook", 0, 10).await.unwrap_err(), SyncError::SessionInvalid);

    let second = server.sign_in(EMAIL, b"auth", "Alex phone").await.unwrap();
    let devices = server.devices(&s.session_token).await.unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().find(|d| d.id == s.session_id).unwrap().current);
    assert!(!devices.iter().find(|d| d.id == second.session.session_id).unwrap().current);

    server.revoke_device(&s.session_token, &second.session.session_id).await.unwrap();
    assert_eq!(server.status(&second.session.session_token).await.unwrap_err(), SyncError::SessionInvalid);
    server.status(&s.session_token).await.unwrap();
}

#[tokio::test]
async fn passphrase_change_revokes_other_sessions() {
    let (server, s) = setup().await;
    let other = server.sign_in(EMAIL, b"auth", "Alex phone").await.unwrap();
    let req = ChangePassphrase {
        auth_key: b"wrong".to_vec(),
        new_auth_key: b"auth2".to_vec(),
        new_wrapped_key_pass: b"wrapped-pass-2".to_vec(),
        kdf: Kdf::default(),
    };
    assert_eq!(server.change_passphrase(&s.session_token, &req).await.unwrap_err(), SyncError::BadCredentials);

    let req = ChangePassphrase { auth_key: b"auth".to_vec(), ..req };
    server.change_passphrase(&s.session_token, &req).await.unwrap();
    assert_eq!(server.status(&other.session.session_token).await.unwrap_err(), SyncError::SessionInvalid);
    server.status(&s.session_token).await.unwrap();
    assert_eq!(server.sign_in(EMAIL, b"auth", "x").await.unwrap_err(), SyncError::BadCredentials);
    let again = server.sign_in(EMAIL, b"auth2", "x").await.unwrap();
    assert_eq!(again.wrapped_key_pass, b"wrapped-pass-2");
}

#[tokio::test]
async fn recovery_is_two_calls_and_revokes_every_session() {
    let (server, s) = setup().await;
    assert_eq!(server.recover_start(EMAIL, b"wrong").await.unwrap_err(), SyncError::BadCredentials);
    assert_eq!(server.recover_start("sam-hash", b"rec-auth").await.unwrap_err(), SyncError::BadCredentials);
    let start = server.recover_start(EMAIL, b"rec-auth").await.unwrap();
    assert_eq!(start.wrapped_key_recovery, b"wrapped-rec");

    let req = Recover {
        email_hash: EMAIL.into(),
        recovery_auth_key: b"rec-auth".to_vec(),
        new_auth_key: b"auth3".to_vec(),
        new_wrapped_key_pass: b"wrapped-pass-3".to_vec(),
        kdf: Kdf::default(),
        device_label: "Alex tablet".into(),
    };
    let done = server.recover(&req).await.unwrap();
    assert_eq!(server.status(&s.session_token).await.unwrap_err(), SyncError::SessionInvalid);
    server.status(&done.session.session_token).await.unwrap();
    server.sign_in(EMAIL, b"auth3", "x").await.unwrap();
}

#[tokio::test]
async fn change_recovery_needs_the_passphrase_key() {
    let (server, s) = setup().await;
    let req = ChangeRecovery {
        auth_key: b"wrong".to_vec(),
        new_recovery_auth_key: b"rec2".to_vec(),
        new_wrapped_key_recovery: b"wrapped-rec-2".to_vec(),
    };
    assert_eq!(server.change_recovery(&s.session_token, &req).await.unwrap_err(), SyncError::BadCredentials);
    server.change_recovery(&s.session_token, &ChangeRecovery { auth_key: b"auth".to_vec(), ..req }).await.unwrap();
    assert_eq!(server.recover_start(EMAIL, b"rec-auth").await.unwrap_err(), SyncError::BadCredentials);
    assert_eq!(server.recover_start(EMAIL, b"rec2").await.unwrap().wrapped_key_recovery, b"wrapped-rec-2");
}

#[tokio::test]
async fn prelogin_returns_the_spaces_kdf_or_the_default() {
    let server = FakeSyncServer::new();
    server.add_licence(KEY, 1);
    let kdf = Kdf { alg: "argon2id".into(), m: 1024, t: 1, p: 1 };
    let mut req = create_req(EMAIL, b"a", KEY);
    req.kdf = kdf.clone();
    server.create_space(&req).await.unwrap();
    assert_eq!(server.prelogin(EMAIL).await.unwrap(), kdf);
    assert_eq!(server.prelogin("sam-hash").await.unwrap(), Kdf::default());
}

#[tokio::test]
async fn delete_space_removes_everything() {
    let (server, s) = setup().await;
    server.push(&s.session_token, "otherlook", vec![change("a", 0, b"1")]).await.unwrap();
    server.delete_space(&s.session_token).await.unwrap();
    assert_eq!(server.status(&s.session_token).await.unwrap_err(), SyncError::SessionInvalid);
    assert_eq!(server.sign_in(EMAIL, b"auth", "x").await.unwrap_err(), SyncError::BadCredentials);
    assert!(server.raw_items("otherlook").is_empty());
    // The licence seat is free again.
    server.create_space(&create_req("sam-hash", b"b", KEY)).await.unwrap();
}

#[tokio::test]
async fn status_counts_items_and_bytes() {
    let (server, s) = setup().await;
    server.push(&s.session_token, "otherlook", vec![change("a", 0, b"12345"), change("b", 0, b"123")]).await.unwrap();
    let st = server.status(&s.session_token).await.unwrap();
    assert_eq!(st.item_count, 2);
    assert_eq!(st.bytes_used, 8);
}

#[tokio::test]
async fn oversize_blobs_and_bad_names_are_refused() {
    let (server, s) = setup().await;
    let big = vec![0u8; 70_000];
    let err = server.push(&s.session_token, "otherlook", vec![change("a", 0, &big)]).await.unwrap_err();
    assert_eq!(err, SyncError::TooLarge("blob_too_large".into()));
    assert!(matches!(
        server.push(&s.session_token, "Bad App", vec![change("a", 0, b"1")]).await.unwrap_err(),
        SyncError::Server(400, _)
    ));
    assert!(matches!(
        server.push(&s.session_token, "otherlook", vec![change("bad id!", 0, b"1")]).await.unwrap_err(),
        SyncError::Server(400, _)
    ));
}

#[tokio::test]
async fn offline_fails_every_call() {
    let (server, s) = setup().await;
    server.set_offline(true);
    let t = &s.session_token;
    assert!(matches!(server.prelogin(EMAIL).await.unwrap_err(), SyncError::Offline(_)));
    assert!(matches!(server.sign_in(EMAIL, b"auth", "x").await.unwrap_err(), SyncError::Offline(_)));
    assert!(matches!(server.status(t).await.unwrap_err(), SyncError::Offline(_)));
    assert!(matches!(server.pull(t, "otherlook", 0, 1).await.unwrap_err(), SyncError::Offline(_)));
    assert!(matches!(server.push(t, "otherlook", vec![]).await.unwrap_err(), SyncError::Offline(_)));
    server.set_offline(false);
    server.status(t).await.unwrap();
}

#[tokio::test]
async fn works_through_a_trait_object() {
    let (server, s) = setup().await;
    let api: &dyn SyncApi = &server;
    assert_eq!(api.status(&s.session_token).await.unwrap().state, SpaceState::Active);
}

#[test]
fn sync_errors_become_human_messages() {
    let e: otherlook_engine::Error = SyncError::BadCredentials.into();
    assert_eq!(e.to_string(), "Wrong email or passphrase");
    let e: otherlook_engine::Error = SyncError::ReadOnly.into();
    assert!(e.to_string().contains("read-only"));
    let e: otherlook_engine::Error = SyncError::Offline("timed out".into()).into();
    assert_eq!(e.to_string(), "Can't reach Otherworld Web Services: timed out");
}

#[test]
fn wire_shapes_match_the_contract() {
    let r = PushResult {
        applied: vec![("a".into(), 3)],
        conflicts: vec![RemoteItem { id: "b".into(), seq: 2, blob: vec![1, 2, 3], updated_at: String::new() }],
        max_seq: 3,
    };
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["applied"][0]["id"], "a");
    assert_eq!(v["applied"][0]["seq"], 3);
    assert_eq!(v["conflicts"][0]["blob"], "AQID");
    assert_eq!(v["maxSeq"], 3);
    let back: PushResult = serde_json::from_value(serde_json::json!({
        "applied": [{"id": "a", "seq": 3}],
        "conflicts": [{"id": "b", "seq": 2, "blob": "AQID"}],
        "maxSeq": 3
    }))
    .unwrap();
    assert_eq!(back.conflicts[0].blob, vec![1, 2, 3]);

    let c = serde_json::to_value(create_req(EMAIL, b"x", KEY)).unwrap();
    assert!(c.get("emailHash").is_some() && c.get("wrappedKeyRecovery").is_some() && c.get("licenceKey").is_some());
    let s: SignIn = serde_json::from_value(serde_json::json!({
        "spaceId": "sp", "sessionId": "se", "sessionToken": "tok", "wrappedKeyPass": "AQID",
        "kdf": {"alg": "argon2id", "m": 65536, "t": 3, "p": 1},
        "status": {"state": "lapsed", "deleteAt": null, "bytesUsed": 0, "itemCount": 0,
            "limits": {"maxBytes": 1, "maxBlobBytes": 1, "maxItemsPerApp": 1, "maxSessions": 1},
            "licence": {"linked": false, "keyHint": null}}
    }))
    .unwrap();
    assert_eq!(s.session.session_token, "tok");
    assert_eq!(s.status.state, SpaceState::Lapsed);
}