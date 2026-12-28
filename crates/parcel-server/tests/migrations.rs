//! Migrations that move data, against the state they meet in production.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parcel_server::db::parcels::{self, ListFilter, SearchMode};
use parcel_server::state::AppState;
use parcel_server::storage::{blob_key, BlobStore, MemoryBlobStore};
use parcel_types::{ArchivedFilter, ListScope};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};

const BEFORE_0005: [&str; 4] = [
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_comments_and_data.sql"),
    include_str!("../migrations/0003_identities_and_sharing.sql"),
    include_str!("../migrations/0004_comment_via_mcp.sql"),
];
const DROP_USERS_SUB: &str = include_str!("../migrations/0005_drop_users_sub.sql");
const TAGS_ARCHIVE_SEARCH: &str = include_str!("../migrations/0006_tags_archive_search.sql");
const HANDLES_SLUGS: &str = include_str!("../migrations/0007_handles_slugs.sql");
const PAGE_TITLES: &str = include_str!("../migrations/0008_page_titles.sql");
const SEARCH_VEC_GUARD: &str = include_str!("../migrations/0009_search_vec_guard.sql");
/// Everything after 0006, in order.
const AFTER_0006: [(&str, &str); 3] = [
    (HANDLES_SLUGS, "0007"),
    (PAGE_TITLES, "0008"),
    (SEARCH_VEC_GUARD, "0009"),
];

/// What the server runs (`db::migrate`), to stop before the newest.
static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

async fn apply(pool: &PgPool, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .map(|_| ())
}

/// Each test pool lives in a schema of its own, whether or not
/// `DATABASE_URL` is set (`require_postgres` would let a set one replace the
/// URL carrying the `search_path`, putting every test in `public`).
#[tokio::test]
async fn test_pools_keep_their_own_search_path() {
    let pool = common::schema_pool().await;
    let schema: String = sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(schema.starts_with("t_"), "{schema}");
    let other: String = sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(&common::schema_pool().await)
        .await
        .unwrap();
    assert!(
        other.starts_with("t_") && other != schema,
        "{other} vs {schema}"
    );
}

#[tokio::test]
async fn dropping_users_sub_refuses_to_strand_a_user() {
    let pool = common::schema_pool().await;
    for sql in BEFORE_0005 {
        apply(&pool, sql).await.expect("earlier migration");
    }
    // A legacy row with no identity (0003 backfills one for every user, so
    // only a hand-edited database looks like this).
    let stranded: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO users (sub, email, name) VALUES ('legacy-sub', 'old@example.com', 'Old')
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let refused = apply(&pool, DROP_USERS_SUB).await.unwrap_err();
    assert!(
        refused.to_string().contains("not dropping users.sub"),
        "{refused}"
    );

    sqlx::query(
        "INSERT INTO user_identities (provider, subject, user_id, email)
         VALUES ('slauth', 'legacy-sub', $1, 'old@example.com')",
    )
    .bind(stranded)
    .execute(&pool)
    .await
    .unwrap();
    apply(&pool, DROP_USERS_SUB)
        .await
        .expect("drops once every user can sign in");
    let column: Option<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = current_schema() AND table_name = 'users' AND column_name = 'sub'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(column, None);
}

/// A parcel as a revision from before 0006 left it: a user, a parcel with
/// one version whose entry page is in the blob store. Returns the owner and
/// the parcel id.
async fn legacy_parcel(pool: &PgPool, blobs: &MemoryBlobStore) -> (uuid::Uuid, String) {
    let owner: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, name) VALUES ('legacy@example.com', 'Legacy') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let page = b"<html><head><title>Ocelot migration plan</title></head>\
        <body><p>The capybara section explains the rollout.</p></body></html>";
    let sha = "a".repeat(64);
    blobs
        .put(
            &blob_key(&sha),
            bytes::Bytes::from_static(page),
            "text/html",
        )
        .await
        .unwrap();
    let id = "legacyparcel";
    let statements = [
        format!("INSERT INTO blobs (sha256, size_bytes) VALUES ('{sha}', {})", page.len()),
        format!(
            "INSERT INTO parcels (id, owner_id, title, description, current_version)
             VALUES ('{id}', '{owner}', 'Ocelot migration plan', 'quarterly numbers', 0)"
        ),
        format!(
            "INSERT INTO parcel_versions (parcel_id, version, entry, file_count, total_bytes)
             VALUES ('{id}', 1, 'index.html', 1, {})",
            page.len()
        ),
        format!(
            "INSERT INTO version_files (parcel_id, version, path, blob_sha256, size_bytes, content_type)
             VALUES ('{id}', 1, 'index.html', '{sha}', {}, 'text/html; charset=utf-8')",
            page.len()
        ),
        format!("UPDATE parcels SET current_version = 1 WHERE id = '{id}'"),
    ];
    for sql in statements {
        apply(pool, &sql).await.expect("legacy fixture");
    }
    (owner, id.to_string())
}

async fn apply_through_0005(pool: &PgPool) {
    for sql in BEFORE_0005 {
        apply(pool, sql).await.expect("earlier migration");
    }
    apply(pool, DROP_USERS_SUB).await.expect("0005");
}

fn mine(owner: uuid::Uuid, query: Option<&str>) -> ListFilter {
    ListFilter {
        scope: ListScope::Mine,
        user_id: owner,
        email: "legacy@example.com".into(),
        tags: vec![],
        archived: ArchivedFilter::Exclude,
        query: query.map(str::to_string),
    }
}

/// 0006 meets parcels that already exist: they get empty tags, aren't
/// archived, and their metadata is searchable at once — before any page
/// text is extracted. The backfill then makes the page text searchable.
#[tokio::test]
async fn tags_and_search_reach_existing_parcels() {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    let blobs = Arc::new(MemoryBlobStore::default());
    let (owner, id) = legacy_parcel(&pool, &blobs).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");

    let (tags, archived, text, attempts): (
        Vec<String>,
        Option<time::OffsetDateTime>,
        Option<String>,
        i16,
    ) = sqlx::query_as(
        "SELECT tags, archived_at, search_text, search_attempts FROM parcels WHERE id = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(tags.is_empty() && archived.is_none() && text.is_none() && attempts == 0);

    // Today's queries read 0007's columns too (it is additive).
    apply(&pool, HANDLES_SLUGS).await.expect("0007");
    for (query, found) in [
        (Some("ocelot"), true),    // title, full text
        (Some("quarterly"), true), // description
        (Some("migrat"), true),    // title substring
        (Some("capybara"), false), // page text: not extracted yet
        (None, true),
    ] {
        let (rows, total) = parcels::search(&pool, &mine(owner, query), SearchMode::Exact, 50, 0)
            .await
            .unwrap();
        assert_eq!(total, i64::from(found), "{query:?}");
        assert_eq!(rows.len(), usize::from(found), "{query:?}");
    }

    let state = AppState::with_parts(
        common::test_config("http://127.0.0.1:9"),
        pool.clone(),
        reqwest::Client::new(),
        blobs,
    );
    let report = parcel_server::search::drain(&state, None, parcel_server::search::MAX_ATTEMPTS)
        .await
        .unwrap();
    assert_eq!(report.indexed, 1);
    let (rows, total) = parcels::search(
        &pool,
        &mine(owner, Some("capybara")),
        SearchMode::Exact,
        50,
        0,
    )
    .await
    .unwrap();
    assert_eq!(total, 1);
    let snippet = parcel_server::search::segments(rows[0].headline.as_deref().unwrap()).unwrap();
    assert!(
        snippet
            .segments
            .iter()
            .any(|s| s.hit && s.text == "capybara"),
        "{snippet:?}"
    );
}

/// A version published by a revision that knows nothing of search (a plain
/// `UPDATE … SET current_version`) still clears the stale page text, and
/// the old page's words leave `search_vec` with it: the invalidating
/// trigger runs before the one that rebuilds the vector, and the rebuild
/// fires on a version change although the statement never names
/// `search_text`. The same holds once 0009 guards the rebuild: clearing the
/// text is a change to the document.
#[tokio::test]
async fn a_version_bump_from_an_old_revision_clears_the_page_text() {
    version_bump_clears_the_page_text(&[]).await;
    version_bump_clears_the_page_text(&AFTER_0006).await;
}

async fn version_bump_clears_the_page_text(later: &[(&str, &str)]) {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    let blobs = Arc::new(MemoryBlobStore::default());
    let (_, id) = legacy_parcel(&pool, &blobs).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");
    for (sql, name) in later {
        apply(&pool, sql).await.expect(name);
    }
    apply(
        &pool,
        "UPDATE parcels SET search_text = 'the capybara section', search_attempts = 3",
    )
    .await
    .unwrap();
    let matches = |word: &'static str| {
        let pool = pool.clone();
        let id = id.clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                "SELECT search_vec @@ to_tsquery('english', $2) FROM parcels WHERE id = $1",
            )
            .bind(id)
            .bind(word)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(matches("capybara").await);

    // Touching other columns (a comment counter, the same version) keeps it.
    apply(
        &pool,
        "UPDATE parcels SET comments_rev = comments_rev + 1, current_version = current_version",
    )
    .await
    .unwrap();
    assert!(matches("capybara").await);

    // What an older revision's publish does.
    for sql in [
        format!(
            "INSERT INTO parcel_versions (parcel_id, version, entry, file_count, total_bytes)
             SELECT parcel_id, 2, entry, file_count, total_bytes FROM parcel_versions
             WHERE parcel_id = '{id}' AND version = 1"
        ),
        format!("UPDATE parcels SET current_version = 2, updated_at = now() WHERE id = '{id}'"),
    ] {
        apply(&pool, &sql).await.unwrap();
    }
    let (text, attempts): (Option<String>, i16) =
        sqlx::query_as("SELECT search_text, search_attempts FROM parcels WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((text, attempts), (None, 0));
    assert!(!matches("capybara").await, "the old page's words are gone");
    assert!(matches("ocelot").await, "the title is still there");
}

/// Archive state lives in the same trigger: an older revision's publish or
/// restore knows nothing of `archived_at`, yet the new version must come back
/// live. Bumps that keep the version leave the archive alone.
#[tokio::test]
async fn a_version_bump_from_an_old_revision_unarchives() {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    let blobs = Arc::new(MemoryBlobStore::default());
    let (_, id) = legacy_parcel(&pool, &blobs).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");
    apply(&pool, "UPDATE parcels SET archived_at = now()")
        .await
        .unwrap();
    let archived = |pool: sqlx::PgPool, id: String| async move {
        sqlx::query_scalar::<_, bool>("SELECT archived_at IS NOT NULL FROM parcels WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert!(archived(pool.clone(), id.clone()).await);

    apply(
        &pool,
        "UPDATE parcels SET comments_rev = comments_rev + 1, current_version = current_version",
    )
    .await
    .unwrap();
    assert!(
        archived(pool.clone(), id.clone()).await,
        "the same version keeps it archived"
    );

    for sql in [
        format!(
            "INSERT INTO parcel_versions (parcel_id, version, entry, file_count, total_bytes)
             SELECT parcel_id, 2, entry, file_count, total_bytes FROM parcel_versions
             WHERE parcel_id = '{id}' AND version = 1"
        ),
        format!("UPDATE parcels SET current_version = 2, updated_at = now() WHERE id = '{id}'"),
    ] {
        apply(&pool, &sql).await.unwrap();
    }
    assert!(
        !archived(pool.clone(), id.clone()).await,
        "the new version is live"
    );
}

/// 0007 gives every existing user a handle, oldest account first, and the
/// adversarial cases come out valid, unique and as predicted: a base that
/// already looks suffixed, `+tags`, `.`/`_`, nothing usable, 32-character
/// cuts (with and without a `-` at the cut), non-ASCII letters.
#[tokio::test]
async fn handles_backfill_existing_users_uniquely() {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");
    let long = "a".repeat(40);
    let dash_at_cut = format!("{}-yyy", "b".repeat(31));
    let cases: Vec<(String, &str)> = vec![
        ("alice-2@a.test".into(), "alice-2"),
        ("alice@a.test".into(), "alice"),
        ("Alice+work@b.test".into(), "alice-3"),
        ("a.b@x.test".into(), "a-b"),
        ("a_b@y.test".into(), "a-b-2"),
        ("!!!@x.test".into(), "user"),
        ("+tag@x.test".into(), "user-2"),
        (format!("{long}@x.test"), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        (format!("{long}@y.test"), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-2"),
        (
            format!("{dash_at_cut}@x.test"),
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ),
        (
            format!("{dash_at_cut}@y.test"),
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-2",
        ),
        ("x..--__y@x.test".into(), "x-y"),
        ("Ünïcödé@x.test".into(), "ncd"),
        ("we@ird@x.test".into(), "weird"),
        ("-.-@x.test".into(), "user-3"),
    ];
    for (i, (email, _)) in cases.iter().enumerate() {
        // Created in this order (the backfill goes oldest first).
        sqlx::query(
            "INSERT INTO users (email, name, created_at)
             VALUES ($1, '', now() - make_interval(secs => $2))",
        )
        .bind(email)
        .bind(1000.0 - i as f64)
        .execute(&pool)
        .await
        .unwrap();
    }
    apply(&pool, HANDLES_SLUGS).await.expect("0007");

    let got: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT u.email, h.handle, h.is_current FROM users u
         JOIN user_handles h ON h.user_id = u.id ORDER BY u.created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(got.len(), cases.len(), "one handle per user");
    for ((email, handle, current), (want_email, want)) in got.iter().zip(&cases) {
        assert_eq!(email, want_email);
        assert_eq!(handle, want, "{email}");
        assert!(current);
        assert_eq!(
            parcel_types::slugs::normalize_handle(handle).as_deref(),
            Ok(handle.as_str()),
            "{handle} is a valid handle"
        );
    }
    // Running the allocation again changes nothing.
    let again: Vec<String> = sqlx::query_scalar(
        "SELECT parcel_allocate_handle(id, email) FROM users ORDER BY created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected: Vec<String> = cases.iter().map(|(_, h)| h.to_string()).collect();
    assert_eq!(again, expected);
}

/// 0008 meets file rows from before page titles, and an older revision
/// keeps writing rows without one during the rollover: both read as pages
/// with no title on record.
#[tokio::test]
async fn page_titles_start_empty_and_old_revisions_still_insert() {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    let blobs = Arc::new(MemoryBlobStore::default());
    let (_, id) = legacy_parcel(&pool, &blobs).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");
    for (sql, name) in AFTER_0006 {
        apply(&pool, sql).await.expect(name);
    }
    // What an older revision's merge publish writes.
    for sql in [
        format!(
            "INSERT INTO parcel_versions (parcel_id, version, entry, file_count, total_bytes)
             SELECT parcel_id, 2, entry, file_count, total_bytes FROM parcel_versions
             WHERE parcel_id = '{id}' AND version = 1"
        ),
        format!(
            "INSERT INTO version_files (parcel_id, version, path, blob_sha256, size_bytes, content_type)
             SELECT parcel_id, 2, path, blob_sha256, size_bytes, content_type FROM version_files
             WHERE parcel_id = '{id}' AND version = 1"
        ),
        format!("UPDATE parcels SET current_version = 2 WHERE id = '{id}'"),
    ] {
        apply(&pool, &sql).await.expect("old revision's publish");
    }
    for version in [1, 2] {
        let files = parcels::version_files(&pool, &id, version).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].page_title, None);
        let pages = parcel_server::http::views::pages("index.html", &files);
        assert_eq!(pages.len(), 1);
        assert_eq!(
            (pages[0].path.as_str(), pages[0].title.as_deref()),
            ("index.html", None)
        );
    }
}

/// 0009 meets existing parcels, and an older revision's writes run through
/// the guarded function too: a comment-counter bump that names
/// `current_version` without changing it keeps the vector (here a
/// sentinel), a version bump over stored page text rebuilds it without the
/// old page's words, and a bump with the text already gone keeps it.
#[tokio::test]
async fn the_search_vector_guard_meets_existing_parcels_and_old_revisions() {
    let pool = common::schema_pool().await;
    apply_through_0005(&pool).await;
    let blobs = Arc::new(MemoryBlobStore::default());
    let (owner, id) = legacy_parcel(&pool, &blobs).await;
    apply(&pool, TAGS_ARCHIVE_SEARCH).await.expect("0006");
    apply(
        &pool,
        "UPDATE parcels SET search_text = 'the capybara section'",
    )
    .await
    .unwrap();
    for (sql, name) in AFTER_0006 {
        apply(&pool, sql).await.expect(name);
    }
    // Existing vectors are untouched by the migration, and still match.
    let (rows, total) = parcels::search(
        &pool,
        &mine(owner, Some("capybara")),
        SearchMode::Exact,
        50,
        0,
    )
    .await
    .unwrap();
    assert_eq!((rows.len(), total), (1, 1));

    let sentinel = "UPDATE parcels SET search_vec = 'sentinel'::tsvector";
    let is_sentinel = || async {
        sqlx::query_scalar::<_, bool>("SELECT search_vec = 'sentinel'::tsvector FROM parcels")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let bump = [
        format!(
            "INSERT INTO parcel_versions (parcel_id, version, entry, file_count, total_bytes)
             SELECT parcel_id, version + 1, entry, file_count, total_bytes FROM parcel_versions
             WHERE parcel_id = '{id}' ORDER BY version DESC LIMIT 1"
        ),
        format!(
            "UPDATE parcels SET current_version = current_version + 1, updated_at = now()
             WHERE id = '{id}'"
        ),
    ];

    apply(&pool, sentinel).await.unwrap();
    apply(
        &pool,
        "UPDATE parcels SET comments_rev = comments_rev + 1, current_version = current_version",
    )
    .await
    .unwrap();
    assert!(
        is_sentinel().await,
        "an unchanged document keeps its vector"
    );

    for sql in &bump {
        apply(&pool, sql).await.unwrap();
    }
    assert!(!is_sentinel().await, "clearing the text rebuilds it");
    for (query, found) in [("capybara", false), ("ocelot", true)] {
        let (_, total) =
            parcels::search(&pool, &mine(owner, Some(query)), SearchMode::Exact, 50, 0)
                .await
                .unwrap();
        assert_eq!(total, i64::from(found), "{query}");
    }

    apply(&pool, sentinel).await.unwrap();
    for sql in &bump {
        apply(&pool, sql).await.unwrap();
    }
    assert!(is_sentinel().await, "no text to clear: nothing changed");
}

/// A schema as v2026.12.27.2 leaves it, ledger included, with a user who has
/// an old API token and an approved old login besides what stays.
async fn schema_before_0010() -> PgPool {
    let pool = common::schema_pool().await;
    MIGRATIONS.run_to(9, &pool).await.expect("through 0009");
    let (owner, _) = legacy_parcel(&pool, &MemoryBlobStore::default()).await;
    for sql in [
        format!(
            "INSERT INTO user_identities (provider, subject, user_id, email)
             VALUES ('slauth', 'subject', '{owner}', 'legacy@example.com')"
        ),
        format!(
            "INSERT INTO api_tokens (user_id, name, token_hash, prefix_display, created_via)
             VALUES ('{owner}', 'laptop', 'token-hash', 'pcl_abcd', 'device')"
        ),
        format!(
            "INSERT INTO device_authorizations
                 (device_code_hash, user_code, client_name, status, user_id, interval_secs, expires_at)
             VALUES ('code-hash', 'ABCD-EFGH', 'laptop', 'approved', '{owner}', 5, now())"
        ),
    ] {
        apply(&pool, &sql).await.expect("a row of the old tables");
    }
    pool
}

/// Every table with all its rows, as text, but for the ledger's.
async fn contents(pool: &PgPool) -> BTreeMap<String, String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables
         WHERE schemaname = current_schema() AND tablename <> '_sqlx_migrations'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut contents = BTreeMap::new();
    for table in tables {
        let rows: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT coalesce(string_agg(t::text, E'\n' ORDER BY t::text), '') FROM {table} t"
        )))
        .fetch_one(pool)
        .await
        .unwrap();
        contents.insert(table, rows);
    }
    contents
}

async fn newest_applied(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
        .fetch_one(pool)
        .await
        .unwrap()
}

const OLD_TABLES: [&str; 2] = ["api_tokens", "device_authorizations"];

/// 0010 takes the two tables with their rows, and nothing else.
#[tokio::test]
async fn dropping_the_old_token_tables_leaves_everything_else() {
    let pool = schema_before_0010().await;
    let mut expected = contents(&pool).await;
    for table in ["users", "user_identities", "parcels", "version_files"] {
        assert!(!expected[table].is_empty(), "{table} has a row to lose");
    }
    for table in OLD_TABLES {
        let rows = expected.remove(table).expect("it is there before 0010");
        assert!(!rows.is_empty(), "{table} isn't empty");
    }

    parcel_server::db::migrate(&pool).await.expect("0010");

    assert_eq!(contents(&pool).await, expected);
    assert!(newest_applied(&pool).await >= 10);
}

/// One run of the migrate job: a connection of its own, closed afterwards as
/// the job's is when it exits. sqlx keeps its advisory lock when a migration
/// fails, so on a connection that lives on, the next run would wait for ever.
async fn migrate_job(pool: &PgPool) -> anyhow::Result<()> {
    let job = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await?;
    let result = parcel_server::db::migrate(&job).await;
    job.close().await;
    result
}

/// 0010 needs `users` to itself. When something keeps reading it, the
/// migration gives up after about 5 seconds, as an error the job's log can
/// name, and has changed nothing; run again, it goes through.
#[tokio::test]
async fn dropping_them_gives_up_on_a_busy_users_table() {
    let pool = schema_before_0010().await;
    let before = contents(&pool).await;
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users")
        .execute(&mut *reader)
        .await
        .unwrap();

    let job = tokio::spawn({
        let pool = pool.clone();
        async move { migrate_job(&pool).await }
    });
    // Counted from when it is seen to wait for `users`: before that it may
    // have waited its turn behind other tests' migrations.
    let waits = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_locks
                 WHERE NOT granted AND mode = 'AccessExclusiveLock'
                   AND relation = to_regclass('users')
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), waits)
        .await
        .expect("it comes to wait for `users`");
    let start = Instant::now();
    let refused = tokio::time::timeout(Duration::from_secs(20), job)
        .await
        .expect("it doesn't wait for the reader")
        .unwrap()
        .expect_err("the reader is still there");
    let waited = start.elapsed();

    let message = format!("{refused:#}");
    assert!(
        message.contains("migration 10: ") && message.contains("55P03"),
        "{message}"
    );
    assert!(waited >= Duration::from_secs(3), "{waited:?}");
    assert_eq!(contents(&pool).await, before);
    assert_eq!(newest_applied(&pool).await, 9);

    reader.rollback().await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), migrate_job(&pool))
        .await
        .expect("nothing is left to wait for")
        .expect("run again");
    for table in OLD_TABLES {
        assert!(!contents(&pool).await.contains_key(table), "{table}");
    }
}
