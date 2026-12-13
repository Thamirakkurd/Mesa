//! Extract `NavHost` `composable("route")` route names from Kotlin files.

/// Return all route strings found in `composable("...")` calls.
pub fn extract_nav_routes(kt_files: &[(&str, &str)]) -> Vec<String> {
    let mut routes = Vec::new();
    for (_, text) in kt_files {
        for line in text.lines() {
            if let Some(idx) = line.find("composable(\"") {
                let rest = &line[idx + "composable(\"".len()..];
                if let Some(end) = rest.find('"') {
                    let route = rest[..end].to_owned();
                    if !route.is_empty() && !routes.contains(&route) {
                        routes.push(route);
                    }
                }
            }
        }
    }
    routes
}
