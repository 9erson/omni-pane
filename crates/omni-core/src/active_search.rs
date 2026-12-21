//! Per-tab browser navigation state that preserves the typed search query in
//! the address bar while Google results load. Pure model logic, GPUI-free.

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH_URL: &str = "https://www.google.com/search?q=rust%20gpui";

    #[test]
    fn search_start_preserves_typed_query_and_persists_search_url() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("  rust gpui  ", SEARCH_URL.to_string());
        assert_eq!(nav.display_url(), "rust gpui");
        assert_eq!(nav.persisted_url(), SEARCH_URL);
        assert!(nav.is_active_search());
    }

    #[test]
    fn page_load_matching_search_keeps_display_and_updates_persisted_url() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        let outcome = nav.page_loaded(SEARCH_URL.to_string());
        assert_eq!(outcome, PageLoadOutcome::PreservedSearch);
        assert_eq!(nav.display_url(), "rust gpui");
        assert_eq!(nav.persisted_url(), SEARCH_URL);
    }

    #[test]
    fn google_query_redirect_for_same_search_preserves_display() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        let redirect: String =
            "https://www.google.com/search?q=rust%20gpui&client=firefox-b-d&sca_esv=abc".into();
        let outcome = nav.page_loaded(redirect.clone());
        assert_eq!(outcome, PageLoadOutcome::PreservedSearch);
        assert_eq!(nav.display_url(), "rust gpui");
        assert_eq!(nav.persisted_url(), redirect);
    }

    #[test]
    fn result_click_clears_preserved_query_and_syncs_display() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        let destination = "https://docs.rs/gpui";
        let outcome = nav.page_loaded(destination.into());
        assert_eq!(outcome, PageLoadOutcome::Synced);
        assert!(!nav.is_active_search());
        assert_eq!(nav.display_url(), destination);
        assert_eq!(nav.persisted_url(), destination);
    }

    #[test]
    fn google_search_for_different_query_clears_preserved_display() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        let other = "https://www.google.com/search?q=tokio";
        assert_eq!(nav.page_loaded(other.into()), PageLoadOutcome::Synced);
        assert_eq!(nav.display_url(), other);
    }

    #[test]
    fn new_submission_replaces_preserved_query() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        nav.begin_search(
            "tokio runtime",
            "https://www.google.com/search?q=tokio%20runtime".into(),
        );
        assert_eq!(nav.display_url(), "tokio runtime");
        assert_eq!(
            nav.persisted_url(),
            "https://www.google.com/search?q=tokio%20runtime"
        );
    }

    #[test]
    fn programmatic_navigation_clears_preserved_query() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        nav.navigate("https://example.com/".into());
        assert!(!nav.is_active_search());
        assert_eq!(nav.display_url(), "https://example.com/");
        assert_eq!(nav.persisted_url(), "https://example.com/");
    }

    #[test]
    fn back_to_search_results_resumes_preserved_query() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        assert_eq!(
            nav.page_loaded("https://docs.rs/gpui".into()),
            PageLoadOutcome::Synced
        );
        // Back/Forward elsewhere syncs the address bar to the real URL; back
        // onto the search results page re-attaches the preserved query.
        assert_eq!(
            nav.page_loaded(SEARCH_URL.to_string()),
            PageLoadOutcome::PreservedSearch
        );
        assert_eq!(nav.display_url(), "rust gpui");
    }

    #[test]
    fn plain_navigation_page_loads_never_report_preserved() {
        let mut nav = BrowserTabNav::new();
        nav.navigate("https://example.com/".into());
        assert_eq!(
            nav.page_loaded("https://example.com/page".into()),
            PageLoadOutcome::Synced
        );
    }
}

/// Whether a page-load URL update kept an active search's preserved display.
#[derive(Debug, PartialEq, Eq)]
pub enum PageLoadOutcome {
    /// The URL belongs to the active search; the typed query stays displayed.
    PreservedSearch,
    /// The URL is a different destination; the display resumes normal sync.
    Synced,
}

/// Navigation state for one browser tab: the real loaded URL plus optional
/// active-search display state preserving the user's typed query.
#[derive(Debug, Default)]
pub struct BrowserTabNav {
    loaded_url: String,
    active_search: Option<ActiveSearch>,
    /// The most recent search after its display was released; remembered so
    /// Back/Forward onto the results page re-attaches the preserved query.
    detached_search: Option<ActiveSearch>,
}

#[derive(Debug)]
struct ActiveSearch {
    query: String,
    search_url: String,
}

impl BrowserTabNav {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a direct or programmatic navigation; any preserved query clears.
    pub fn navigate(&mut self, url: String) {
        self.active_search = None;
        self.detached_search = None;
        self.loaded_url = url;
    }

    /// Record an address-bar search submission; preserves the trimmed input.
    pub fn begin_search(&mut self, input: &str, search_url: String) {
        let active = ActiveSearch {
            query: input.trim().to_string(),
            search_url: search_url.clone(),
        };
        self.active_search = Some(active);
        self.detached_search = None;
        self.loaded_url = search_url;
    }

    /// Fold a page-load URL update into the state and report whether the
    /// preserved query display survives.
    pub fn page_loaded(&mut self, url: String) -> PageLoadOutcome {
        let candidates = [self.active_search.as_ref(), self.detached_search.as_ref()];
        let matched = candidates
            .into_iter()
            .flatten()
            .any(|search| url == search.search_url || matches_google_query(&url, &search.query));
        if matched {
            if let Some(search) = self.detached_search.take() {
                self.active_search = Some(search);
            }
            self.loaded_url = url;
            return PageLoadOutcome::PreservedSearch;
        }
        self.detached_search = self.active_search.take();
        self.loaded_url = url;
        PageLoadOutcome::Synced
    }

    /// Text the address bar should show (the typed query while preserved).
    pub fn display_url(&self) -> String {
        match &self.active_search {
            Some(active) => active.query.clone(),
            None => self.loaded_url.clone(),
        }
    }

    /// The real loaded URL for persistence, tabs and the Metadata Inspector.
    pub fn persisted_url(&self) -> String {
        self.loaded_url.clone()
    }

    /// Whether a search display is currently preserved.
    pub fn is_active_search(&self) -> bool {
        self.active_search.is_some()
    }
}

/// True for a Google `/search` URL whose `q` parameter equals `query`.
fn matches_google_query(url: &str, query: &str) -> bool {
    let Some(parsed) = url::Url::parse(url).ok() else {
        return false;
    };
    if parsed.host_str() != Some("www.google.com") || parsed.path() != "/search" {
        return false;
    }
    parsed
        .query_pairs()
        .into_iter()
        .any(|(key, value)| key == "q" && value == query)
}
