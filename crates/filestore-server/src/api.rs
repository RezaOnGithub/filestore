//! HTTP API. Every handler that touches the catalog runs as a job on the
//! single worker; `/api/status` and cancellation read shared state only.
//!
//! Every response that is not 2xx has the body `{"error": "<message>"}`:
//! handler errors, input the extractors reject, unknown routes, wrong
//! methods, and (from `auth.rs`) a missing token. The one extension is a
//! rejected link statement, whose 400 also lists its `failures`.
//! doc/API.md lists the status codes.

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Json, OptionalFromRequest, OriginalUri, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use filestore::scan::{self, Operation, ScanRequest, Target};
use filestore::semantic::{self, NewRevision};
use filestore::extract::ExtractorRequest;
use filestore::links::{self, Submission};
use filestore::manifest::{self, RecordQuery};
use filestore::{Error, advise, artifacts, bundles, catalog, converter, ledger, query};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::worker::Handle;

pub struct ApiError {
    status: StatusCode,
    message: String,
    /// A rejected link statement's first failures and their total, beside
    /// the message.
    failures: Option<(Value, usize)>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
            failures: None,
        }
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let status = match &e {
            Error::Invalid(_) | Error::Rejected(_) => StatusCode::BAD_REQUEST,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Conflict(_) => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let failures = match &e {
            Error::Rejected(r) => serde_json::to_value(&r.failures).ok().map(|f| (f, r.total)),
            _ => None,
        };
        ApiError {
            failures,
            ..ApiError::new(status, e.to_string())
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(r: JsonRejection) -> Self {
        // Axum answers well-formed JSON of the wrong shape with 422; here
        // all input that cannot be parsed is 400. A missing or wrong
        // content type stays 415, a body over the size limit 413.
        let status = match r.status() {
            StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
            s => s,
        };
        ApiError::new(status, r.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(r: QueryRejection) -> Self {
        ApiError::new(r.status(), r.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(r: PathRejection) -> Self {
        ApiError::new(r.status(), r.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.failures {
            None => json!({"error": self.message}),
            Some((failures, total)) => json!({"error": self.message, "failures": failures, "failures_total": total}),
        };
        (self.status, Json(body)).into_response()
    }
}

/// `Json`, rejecting with an `ApiError`.
struct ApiJson<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        let Json(v) = <Json<T> as FromRequest<S>>::from_request(req, state).await?;
        Ok(ApiJson(v))
    }
}

/// An optional body: absent when the request has no content type.
impl<T: DeserializeOwned, S: Send + Sync> OptionalFromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, ApiError> {
        let v = <Json<T> as OptionalFromRequest<S>>::from_request(req, state).await?;
        Ok(v.map(|Json(v)| ApiJson(v)))
    }
}

/// A JSON Lines body, `Content-Type: application/jsonl` (or
/// `application/x-ndjson`), as text, rejecting with an `ApiError`.
struct ApiJsonLines(String);

impl<S: Send + Sync> FromRequest<S> for ApiJsonLines {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        let mime = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(|v| v.trim().to_ascii_lowercase());
        if !matches!(mime.as_deref(), Some("application/jsonl" | "application/x-ndjson")) {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "expected a JSON Lines body with `Content-Type: application/jsonl`",
            ));
        }
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|r| ApiError::new(r.status(), r.body_text()))?;
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "the body is not UTF-8"))?;
        Ok(ApiJsonLines(text))
    }
}

/// `Query`, rejecting with an `ApiError`.
struct ApiQuery<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Query(v) = Query::<T>::from_request_parts(parts, state).await?;
        Ok(ApiQuery(v))
    }
}

/// `Path`, rejecting with an `ApiError`.
struct ApiPath<T>(T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Path(v) = Path::<T>::from_request_parts(parts, state).await?;
        Ok(ApiPath(v))
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn ok<T: serde::Serialize>(v: T) -> ApiResult {
    Ok(Json(serde_json::to_value(v).map_err(Error::from)?))
}

/// The largest link statement `POST /api/link-statements` takes. Other
/// bodies keep Axum's 2 MiB; a bundle's statement has a line per file.
pub const STATEMENT_BODY_LIMIT: usize = 64 << 20;
/// The largest body `POST /api/converters` takes: a script of up to 1 MiB,
/// as a JSON string, whose escapes can make it several times longer.
pub const CONVERTER_BODY_LIMIT: usize = 8 << 20;

/// The API, under `/api`.
pub fn router(h: Handle) -> Router {
    // `nest` leaves `/api/` itself to the outer fallback, the web UI.
    Router::new()
        .nest("/api", routes(h))
        .route("/api/", any(not_found))
}

fn routes(h: Handle) -> Router {
    Router::new()
        .route("/status", get(status))
        .route("/tree", get(tree))
        .route("/dir", get(dir))
        .route("/location", get(location))
        .route("/search", get(search))
        .route("/files", get(files))
        .route("/blobs", get(blobs))
        .route("/blobs/{id}", get(blob))
        .route("/blobs/{id}/artifacts/{name}", get(artifact))
        .route(
            "/blobs/{id}/thumbnail-override",
            axum::routing::put(set_thumbnail_override).delete(clear_thumbnail_override),
        )
        .route("/scans", get(scans).post(create_scan))
        .route("/scans/{id}", get(scan_detail))
        .route("/scans/{id}/cancel", post(cancel_scan))
        .route("/suggestions", get(suggestions))
        .route("/suggestions/{id}/accept", post(accept_suggestion))
        .route("/tags", get(tags).post(create_tag))
        .route("/tags/{id}", get(tag_targets).patch(rename_tag))
        .route("/tag-hierarchies", post(create_hierarchy))
        .route("/assignments", post(assign))
        .route("/lineages", get(lineages).post(create_lineage))
        .route("/lineages/{id}", get(lineage).patch(rename_lineage).delete(remove_lineage))
        .route("/lineages/{id}/revisions", post(add_revision))
        .route("/revisions/{id}", axum::routing::patch(update_revision).delete(remove_revision))
        .route(
            "/link-statements",
            get(statements).post(submit_statement).layer(DefaultBodyLimit::max(STATEMENT_BODY_LIMIT)),
        )
        .route("/link-statements/{id}", get(statement))
        .route("/link-statements/{id}/withdraw", post(withdraw_statement))
        .route("/link-statements/{id}/dismiss", post(dismiss_check))
        .route("/link-statements/{id}/undo-dismiss", post(undo_dismissal))
        .route("/bundle-checks/{scan}", get(bundle_check))
        .route(
            "/converters",
            get(converters).post(register_converter).layer(DefaultBodyLimit::max(CONVERTER_BODY_LIMIT)),
        )
        .route("/converters/{name}/{version}", get(converter_detail))
        .route("/manifests", get(manifests))
        .route("/manifests/{id}", get(manifest_detail))
        .route("/manifests/{id}/records", get(manifest_records))
        .route("/history", get(history))
        .route("/root/adopt", post(adopt_root))
        .route("/settings", get(settings).put(put_settings))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(not_found)
        .with_state(h)
}

async fn not_found(OriginalUri(uri): OriginalUri) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("no such API route: {}", uri.path()))
}

async fn method_not_allowed(method: Method, OriginalUri(uri): OriginalUri) -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        format!("{method} is not allowed on {}", uri.path()),
    )
}

async fn status(State(h): State<Handle>) -> ApiResult {
    ok(h.status())
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    history: bool,
}

async fn tree(State(h): State<Handle>, ApiQuery(q): ApiQuery<PathQuery>) -> ApiResult {
    ok(h.call(move |w| query::tree(&w.cat, &q.path)).await?)
}

async fn dir(State(h): State<Handle>, ApiQuery(q): ApiQuery<PathQuery>) -> ApiResult {
    ok(h.call(move |w| query::dir_view(&w.cat, &q.path, q.history)).await?)
}

/// Answered as serialized, not through `ok`, like the other views whose
/// links carry the JSON value they name: it reaches the client as stored.
async fn location(State(h): State<Handle>, ApiQuery(q): ApiQuery<PathQuery>) -> Result<Json<query::LocationDetail>, ApiError> {
    Ok(Json(h.call(move |w| query::location_detail(&w.cat, &q.path)).await?))
}

#[derive(Deserialize)]
struct FilesQuery {
    #[serde(default)]
    path: String,
    limit: Option<usize>,
}

/// The current files below a directory, and whether a statement could name
/// each by path now.
async fn files(State(h): State<Handle>, ApiQuery(q): ApiQuery<FilesQuery>) -> ApiResult {
    ok(h.call(move |w| links::files_below(&w.cat.conn, &q.path, q.limit.unwrap_or(links::FILES_LIMIT))).await?)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search(State(h): State<Handle>, ApiQuery(q): ApiQuery<SearchQuery>) -> ApiResult {
    ok(h.call(move |w| query::search(&w.cat, &q.q, 500)).await?)
}

#[derive(Deserialize)]
struct BlobsQuery {
    #[serde(default)]
    filter: String,
    q: Option<String>,
}

async fn blobs(State(h): State<Handle>, ApiQuery(q): ApiQuery<BlobsQuery>) -> ApiResult {
    ok(h.call(move |w| query::blobs(&w.cat, &q.filter, q.q.as_deref(), 2000)).await?)
}

async fn blob(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> Result<Json<query::BlobDetail>, ApiError> {
    Ok(Json(h.call(move |w| query::blob_detail(&w.cat, &id)).await?))
}

/// An artifact's bytes, read from the catalog directory once the worker has
/// found the result that refers to it. The name identifies the extractor
/// identity, so the bytes under one URL never change.
async fn artifact(State(h): State<Handle>, ApiPath((id, name)): ApiPath<(String, String)>) -> Result<Response, ApiError> {
    let a = h.call(move |w| artifacts::read(&w.cat.conn, w.cat.dir(), &id, &name)).await?;
    let headers = [
        (header::CONTENT_TYPE, a.media_type),
        (header::CACHE_CONTROL, "private, max-age=31536000, immutable".into()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
    ];
    Ok((headers, a.bytes).into_response())
}

#[derive(Deserialize)]
struct OverrideBody {
    /// The Blob whose thumbnail is shown.
    blob: String,
}

async fn set_thumbnail_override(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<OverrideBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::set_thumbnail_override(&w.cat.conn, &id, &b.blob)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

async fn clear_thumbnail_override(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::clear_thumbnail_override(&w.cat.conn, &id)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

async fn scans(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| query::scans(&w.cat.conn, 500)).await?)
}

async fn scan_detail(State(h): State<Handle>, ApiPath(id): ApiPath<i64>) -> ApiResult {
    ok(h.call(move |w| query::scan_detail(&w.cat.conn, id)).await?)
}

#[derive(Deserialize)]
struct ScanBody {
    operation: Operation,
    targets: Vec<Target>,
    #[serde(default)]
    extractors: Vec<ExtractorRequest>,
    bundle: Option<String>,
    request_id: Option<String>,
}

async fn create_scan(State(h): State<Handle>, ApiJson(b): ApiJson<ScanBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let mut payload = json!({"operation": b.operation, "targets": b.targets, "extractors": b.extractors});
            if let Some(bundle) = &b.bundle {
                payload["bundle"] = json!(bundle);
            }
            let req = ScanRequest {
                operation: b.operation,
                targets: b.targets,
                extractors: b.extractors,
                bundle: b.bundle,
            };
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "submit_scan", &payload, |cat| {
                scan::submit(&cat.conn, &req, None)
            })?;
            if fresh {
                w.enqueue_scan(v["id"].as_i64().unwrap_or_default());
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

async fn cancel_scan(State(h): State<Handle>, ApiPath(id): ApiPath<i64>) -> ApiResult {
    ok(json!({"cancelled": h.cancel(id)}))
}

async fn suggestions(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| advise::suggestions(&w.cat)).await?)
}

#[derive(Deserialize, Default)]
struct AcceptBody {
    request_id: Option<String>,
}

async fn accept_suggestion(State(h): State<Handle>, ApiPath(id): ApiPath<String>, body: Option<ApiJson<AcceptBody>>) -> ApiResult {
    let b = body.map(|b| b.0).unwrap_or_default();
    ok(h
        .call(move |w| {
            let payload = json!({"suggestion": id});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "accept_suggestion", &payload, |cat| {
                advise::accept(cat, &id)
            })?;
            if fresh {
                // A scan to run, or link statements recorded.
                if let Some(scan) = v["id"].as_i64() {
                    w.enqueue_scan(scan);
                }
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

async fn tags(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| semantic::list_tags(&w.cat.conn)).await?)
}

async fn tag_targets(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h.call(move |w| semantic::tag_targets(&w.cat.conn, &id)).await?)
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

async fn create_hierarchy(State(h): State<Handle>, ApiJson(b): ApiJson<NameBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let id = semantic::create_hierarchy(&w.cat.conn, &b.name)?;
            w.changed();
            Ok(json!({"id": id}))
        })
        .await?)
}

#[derive(Deserialize)]
struct TagBody {
    hierarchy: String,
    parent: Option<String>,
    name: String,
}

async fn create_tag(State(h): State<Handle>, ApiJson(b): ApiJson<TagBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let id = semantic::create_tag(&w.cat.conn, &b.hierarchy, b.parent.as_deref(), &b.name)?;
            w.changed();
            Ok(json!({"id": id}))
        })
        .await?)
}

async fn rename_tag(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<NameBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::rename_tag(&w.cat.conn, &id, &b.name)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

#[derive(Deserialize)]
struct AssignBody {
    target_kind: String,
    target: String,
    hierarchy: String,
    tag: Option<String>,
}

async fn assign(State(h): State<Handle>, ApiJson(b): ApiJson<AssignBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::assign(&w.cat.conn, &b.target_kind, &b.target, &b.hierarchy, b.tag.as_deref())?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

async fn lineages(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| semantic::list_lineages(&w.cat.conn)).await?)
}

async fn lineage(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h.call(move |w| semantic::lineage_detail(&w.cat.conn, &id)).await?)
}

#[derive(Deserialize)]
struct LineageBody {
    title: String,
    #[serde(default)]
    revisions: Vec<NewRevision>,
    suggestion: Option<String>,
    modifications: Option<Value>,
    request_id: Option<String>,
}

async fn create_lineage(State(h): State<Handle>, ApiJson(b): ApiJson<LineageBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"title": b.title, "revisions": b.revisions, "suggestion": b.suggestion});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "create_lineage", &payload, |cat| {
                let tx = catalog::atomic(&cat.conn)?;
                let prov = match &b.suggestion {
                    Some(sid) => {
                        let s = advise::find(cat, sid)?;
                        if !matches!(s.action, advise::Action::CreateLineage { .. }) {
                            return Err(Error::Invalid("that suggestion does not create a Lineage".into()));
                        }
                        Some(advise::record_provenance(&tx, &s, b.modifications.clone())?)
                    }
                    None => None,
                };
                let id = semantic::create_lineage(&tx, &b.title, &b.revisions, prov)?;
                tx.commit()?;
                Ok(json!({"id": id}))
            })?;
            if fresh {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

#[derive(Deserialize)]
struct TitleBody {
    title: String,
}

async fn rename_lineage(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<TitleBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::rename_lineage(&w.cat.conn, &id, &b.title)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

async fn remove_lineage(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::tombstone_lineage(&w.cat.conn, &id)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

#[derive(Deserialize)]
struct RevisionBody {
    blob: String,
    label: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    suggestion: Option<String>,
    request_id: Option<String>,
}

async fn add_revision(State(h): State<Handle>, ApiPath(lineage): ApiPath<String>, ApiJson(b): ApiJson<RevisionBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"lineage": lineage, "blob": b.blob, "label": b.label, "parents": b.parents, "suggestion": b.suggestion});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "add_revision", &payload, |cat| {
                let tx = catalog::atomic(&cat.conn)?;
                let prov = match &b.suggestion {
                    Some(sid) => {
                        let s = advise::find(cat, sid)?;
                        if !matches!(s.action, advise::Action::AddRevision { .. }) {
                            return Err(Error::Invalid("that suggestion does not add a revision".into()));
                        }
                        Some(advise::record_provenance(&tx, &s, None)?)
                    }
                    None => None,
                };
                let rev = NewRevision {
                    blob: b.blob.clone(),
                    label: b.label.clone(),
                    parents: b.parents.iter().cloned().map(semantic::ParentRef::Id).collect(),
                };
                let id = semantic::add_revision(&tx, &lineage, &rev, prov)?;
                tx.commit()?;
                Ok(json!({"id": id}))
            })?;
            if fresh {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

#[derive(Deserialize)]
struct RevisionPatch {
    /// Absent: unchanged; `null` or empty: cleared.
    #[serde(default, deserialize_with = "present")]
    label: Option<Option<String>>,
    parents: Option<Vec<String>>,
}

/// For a field whose absence means something else than `null`: a present
/// field, `null` included, is `Some`; an absent one stays `None`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

async fn update_revision(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<RevisionPatch>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::update_revision(&w.cat.conn, &id, b.label, b.parents)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

async fn remove_revision(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h
        .call(move |w| {
            semantic::tombstone_revision(&w.cat.conn, &id)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

#[derive(Deserialize)]
struct StatementsQuery {
    #[serde(default)]
    history: bool,
    /// Only the statements that name this manifest.
    manifest: Option<String>,
}

async fn statements(State(h): State<Handle>, ApiQuery(q): ApiQuery<StatementsQuery>) -> ApiResult {
    ok(h.call(move |w| links::list(&w.cat.conn, q.history, q.manifest.as_deref())).await?)
}

async fn statement(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> Result<Json<links::StatementDetail>, ApiError> {
    Ok(Json(h.call(move |w| links::detail(&w.cat.conn, &id)).await?))
}

#[derive(Deserialize)]
struct RequestIdQuery {
    request_id: Option<String>,
}

/// Submit a link statement, the JSON Lines body. The request ID, if any,
/// is a query parameter: the body is the statement.
async fn submit_statement(
    State(h): State<Handle>,
    ApiQuery(q): ApiQuery<RequestIdQuery>,
    ApiJsonLines(text): ApiJsonLines,
) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"statement": text});
            let (v, fresh) = ledger::run(&w.cat, q.request_id.as_deref(), "submit_link_statement", &payload, |cat| {
                match links::submit(&cat.conn, &text)? {
                    Submission::Accepted(a) => Ok(a),
                    Submission::Rejected(f) => Err(Error::Rejected(f)),
                }
            })?;
            if fresh {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

async fn withdraw_statement(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h
        .call(move |w| {
            links::withdraw(&w.cat.conn, &id)?;
            w.changed();
            Ok(json!({}))
        })
        .await?)
}

#[derive(Deserialize)]
struct DismissBody {
    base: String,
    scan: i64,
    request_id: Option<String>,
}

/// Dismiss a bundle's latest check at a base, through the ledger.
async fn dismiss_check(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<DismissBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"statement": id, "base": b.base, "scan": b.scan});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "dismiss_bundle_check", &payload, |cat| {
                Ok(json!({"op": bundles::dismiss_check(&cat.conn, &id, &b.base, b.scan)?}))
            })?;
            if fresh {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

#[derive(Deserialize)]
struct UndoDismissalBody {
    base: String,
    request_id: Option<String>,
}

/// Undo the dismissal of a bundle's check at a base, through the ledger.
async fn undo_dismissal(State(h): State<Handle>, ApiPath(id): ApiPath<String>, ApiJson(b): ApiJson<UndoDismissalBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"statement": id, "base": b.base});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "undo_bundle_check_dismissal", &payload, |cat| {
                Ok(json!({"op": bundles::undo_dismissal(&cat.conn, &id, &b.base)?}))
            })?;
            if fresh {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

async fn bundle_check(State(h): State<Handle>, ApiPath(scan): ApiPath<i64>) -> ApiResult {
    ok(h.call(move |w| bundles::check_detail(&w.cat.conn, scan)).await?)
}

async fn converters(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| converter::list(&w.cat.conn)).await?)
}

async fn converter_detail(State(h): State<Handle>, ApiPath((name, version)): ApiPath<(String, String)>) -> ApiResult {
    ok(h.call(move |w| converter::detail(&w.cat.conn, &name, &version)).await?)
}

#[derive(Deserialize)]
struct ConverterBody {
    name: String,
    version: String,
    script: String,
    request_id: Option<String>,
}

/// Register a converter's script, through the ledger. It runs nothing.
async fn register_converter(State(h): State<Handle>, ApiJson(b): ApiJson<ConverterBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            let payload = json!({"name": b.name, "version": b.version, "script": b.script});
            let (v, fresh) = ledger::run(&w.cat, b.request_id.as_deref(), "register_converter", &payload, |cat| {
                converter::register(&cat.conn, &b.name, &b.version, &b.script)
            })?;
            if fresh && !v["op"].is_null() {
                w.changed();
            }
            Ok(v)
        })
        .await?)
}

#[derive(Deserialize)]
struct ManifestsQuery {
    blob: Option<String>,
    path: Option<String>,
}

async fn manifests(State(h): State<Handle>, ApiQuery(q): ApiQuery<ManifestsQuery>) -> ApiResult {
    ok(h.call(move |w| manifest::list(&w.cat.conn, q.blob.as_deref(), q.path.as_deref())).await?)
}

async fn manifest_detail(State(h): State<Handle>, ApiPath(id): ApiPath<String>) -> ApiResult {
    ok(h.call(move |w| manifest::detail(&w.cat.conn, &id)).await?)
}

/// A page of a manifest's records. Answered as serialized, not through
/// `ok`, so that each record's JSON reaches the client as stored, numbers
/// included.
async fn manifest_records(
    State(h): State<Handle>,
    ApiPath(id): ApiPath<String>,
    ApiQuery(q): ApiQuery<RecordQuery>,
) -> Result<Json<manifest::RecordsPage>, ApiError> {
    Ok(Json(h.call(move |w| manifest::records(&w.cat.conn, &id, &q)).await?))
}

async fn history(State(h): State<Handle>) -> ApiResult {
    ok(h.call(move |w| semantic::history(&w.cat.conn, 500)).await?)
}

async fn adopt_root(State(h): State<Handle>) -> ApiResult {
    ok(h
        .call(move |w| {
            let root = w.cat.root().to_path_buf();
            let tx = catalog::atomic(&w.cat.conn)?;
            let id = match scan::adopt_root_identity(&tx, &root) {
                Ok(id) => id,
                Err(e @ Error::Conflict(_)) => {
                    // Nothing to adopt: the root has its recorded identity
                    // again (or never had one), so a pending change is
                    // stale. Clear it after the savepoint rolls back, or the
                    // clearing would be rolled back with it.
                    drop(tx);
                    catalog::delete_meta(&w.cat.conn, "pending_root_change")?;
                    w.changed();
                    return Err(e);
                }
                Err(e) => return Err(e),
            };
            let (public, ctx, ino): (String, String, i64) = tx.query_row(
                "SELECT public_id, fs_context, root_ino FROM epochs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            semantic::record_adoption(&tx, &public, json!({"fs_context": ctx, "root_ino": ino}))?;
            tx.commit()?;
            w.changed();
            Ok(json!({"epoch": public}))
        })
        .await?)
}

async fn settings(State(h): State<Handle>) -> ApiResult {
    ok(h
        .call(move |w| Ok(json!({"verify_horizon_days": w.cat.verify_horizon_days()})))
        .await?)
}

#[derive(Deserialize)]
struct SettingsBody {
    verify_horizon_days: i64,
}

async fn put_settings(State(h): State<Handle>, ApiJson(b): ApiJson<SettingsBody>) -> ApiResult {
    ok(h
        .call(move |w| {
            query::set_horizon(&w.cat, b.verify_horizon_days)?;
            w.changed();
            Ok(json!({"verify_horizon_days": b.verify_horizon_days}))
        })
        .await?)
}
