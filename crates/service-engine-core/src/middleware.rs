//! `src/middleware.ts`: `prepRequestForService(logger)`. Every HTTP request
//! (REST and GraphQL) gets a v4 UUID, sent back as `x-request-id` and kept as
//! `ctx.state.reqId`, and a `service_call` debug record (P-231). The axum
//! layer that calls this is in the facade (prompt 14).

use serde_json::Value;

use crate::log::{Fields, Logger};

/// The request id and its log record: `{ reqId, method, url }`,
/// `"service_call"`. Returns the id.
pub fn prep_request_for_service(logger: &Logger, method: &str, url: &str) -> String {
    let req_id = uuid::Uuid::new_v4().to_string();
    let fields: Fields = [
        ("reqId".to_owned(), Value::from(req_id.clone())),
        ("method".to_owned(), Value::from(method)),
        ("url".to_owned(), Value::from(url)),
    ]
    .into_iter()
    .collect();
    logger.debug(fields, "service_call");
    req_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{Captured, Level};

    #[test]
    fn assigns_a_request_id_and_logs_the_call() {
        let capture = Captured::default();
        let id = prep_request_for_service(&capture.logger("app"), "GET", "/app/service/users?id=1");
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        let (level, rec) = capture.last().unwrap();
        assert_eq!(level, Level::Debug);
        assert_eq!(rec["msg"], "service_call");
        assert_eq!(rec["reqId"], id.as_str());
        assert_eq!(rec["method"], "GET");
        assert_eq!(rec["url"], "/app/service/users?id=1");
    }
}
