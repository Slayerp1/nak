use std::sync::OnceLock;

use crate::core::CallOp;

use super::{Reply, Router, decode_component};

pub(crate) fn check_route(text: &str) {
    static ROUTER: OnceLock<Router> = OnceLock::new();
    let router = ROUTER.get_or_init(|| {
        let reply = |_: &_| Ok(Reply::text("x"));
        Router::new()
            .query("/", reply)
            .query("/users/:id", reply)
            .query("/users/:id/files/*rest", reply)
            .query("/static/x", reply)
            .query("/*all", reply)
            .app(
                "hello",
                Router::new().query("/:a/:b", reply).query("/a/*", reply),
            )
    });
    let (slug, route) = text.split_once('\n').unwrap_or(("", text));
    if let Some(found) = router.find_route(CallOp::Query, slug, route) {
        let path = route.split_once('?').map_or(route, |(path, _)| path);
        for span in &found.params {
            assert!(span.start <= span.end && span.end <= path.len());
            assert!(route.is_char_boundary(span.start) && route.is_char_boundary(span.end));
            let _ = decode_component(&route[span.start..span.end]);
        }
    }
    let _ = decode_component(text);
}
