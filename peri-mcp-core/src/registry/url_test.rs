use super::*;

#[test]
fn strips_trailing_slash_and_preserves_catalog_path() {
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org/catalog/").unwrap(),
        "https://registry.example.org/catalog"
    );
    assert_eq!(
        normalize_registry_base_url("https://registry.modelcontextprotocol.io/").unwrap(),
        "https://registry.modelcontextprotocol.io"
    );
}

#[test]
fn strips_default_https_port() {
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org:443/catalog").unwrap(),
        "https://registry.example.org/catalog"
    );
}

#[test]
fn rejects_userinfo_query_fragment() {
    assert_eq!(
        normalize_registry_base_url("https://user:pass@registry.example.org").unwrap_err(),
        RegistryUrlError::UserinfoForbidden
    );
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org?x=1").unwrap_err(),
        RegistryUrlError::QueryForbidden
    );
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org#frag").unwrap_err(),
        RegistryUrlError::FragmentForbidden
    );
}

#[test]
fn rejects_api_version_in_base() {
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org/v0.1").unwrap_err(),
        RegistryUrlError::ApiVersionInBase
    );
    assert_eq!(
        normalize_registry_base_url("https://registry.example.org/catalog/v0.1").unwrap_err(),
        RegistryUrlError::ApiVersionInBase
    );
}
