//! `POST /api/v1/cli/device`, all that is left of the command line's first
//! sign-in: it tells a command line from before 0.3, whose `parcel login`
//! begins here, to update. No sign-in, no body and no database are needed for
//! that, so it can stay for whoever updates late.

use parcel_types::ErrorBody;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::auth;
use crate::error::AppError;
use crate::state::AppState;

// `deprecated` is for the API description; the router is its one user.
#[allow(deprecated)]
pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(device_start))
}

#[utoipa::path(
    post,
    path = "/cli/device",
    tag = "account",
    description = "Where `parcel` before 0.3 begins its login. Always a 401 whose message says to \
        update it: the command line now signs in at a provider that has `cli` in `/info`.",
    responses((status = 401, body = ErrorBody, description = "This command line is too old"))
)]
#[deprecated]
async fn device_start() -> AppError {
    auth::too_old()
}
