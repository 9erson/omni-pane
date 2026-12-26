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
        assert!(nav.active_search.is_some());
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
        assert!(!nav.active_search.is_some());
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
        assert!(!nav.active_search.is_some());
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

    // #221: one-shot Google-search fallback on WebKit navigation failures.

    #[test]
    fn explicit_navigate_submission_arms_pending_fallback() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("example.com", "https://example.com/".into());
        assert!(nav.is_pending_fallback());
        assert_eq!(nav.persisted_url(), "https://example.com/");
    }

    #[test]
    fn programmatic_navigation_disarms_fallback() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("example.com", "https://example.com/".into());
        nav.navigate("https://example.com/other".into());
        assert!(!nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
    }

    #[test]
    fn committed_load_clears_fallback_arming() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("example.com", "https://example.com/".into());
        nav.page_loaded("https://example.com/".into());
        assert!(!nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
    }

    #[test]
    fn failure_falls_back_once_to_google_search_of_typed_string() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("  example docs  ", "https://example.com/docs".into());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::FallbackSearch {
                query: "example docs".into(),
                url: "https://www.google.com/search?q=example%20docs".into(),
            }
        );
        // The fallback navigation itself never re-arms.
        assert!(!nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
    }

    #[test]
    fn fallback_never_re_arms_after_it_fired() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("broken.test", "https://broken.test/".into());
        assert!(matches!(
            nav.navigation_failed(),
            NavigationFailureOutcome::FallbackSearch { .. }
        ));
        nav.submit_navigate("other.test", "https://other.test/".into());
        assert!(!nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
    }

    #[test]
    fn search_submissions_do_not_arm_fallback() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        assert!(!nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
    }

    #[test]
    fn fallback_coexists_with_active_search_state() {
        let mut nav = BrowserTabNav::new();
        nav.begin_search("rust gpui", SEARCH_URL.to_string());
        nav.submit_navigate("docs.rs", "https://docs.rs/".into());
        assert!(!nav.active_search.is_some());
        assert!(nav.is_pending_fallback());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::FallbackSearch {
                query: "docs.rs".into(),
                url: "https://www.google.com/search?q=docs.rs".into(),
            }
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
/// #221: what resolving a reported WebKit navigation failure should do.
#[derive(Debug, PartialEq, Eq)]
pub enum NavigationFailureOutcome {
    /// No fallback is armed; the failure surfaces without a redirect.
    NoPendingFallback,
    /// A local path or `file:` URL did not load; report it, never search.
    LocalFailure { query: String },
    /// The original typed address should be retried once as a Google search.
    FallbackSearch { query: String, url: String },
}

#[derive(Debug, Default)]
pub struct BrowserTabNav {
    loaded_url: String,
    /// The page on screen, which a download leaves in place.
    committed_url: String,
    active_search: Option<ActiveSearch>,
    /// The most recent search after its display was released; remembered so
    /// Back/Forward onto the results page re-attaches the preserved query.
    detached_search: Option<ActiveSearch>,
    /// #221: typed string from the last explicit address-bar Navigate
    /// submission, held until WebKit commits the load or reports a failure.
    pending_fallback: Option<String>,
    /// #221: set once the one-shot fallback fires; never re-arms afterwards.
    fallback_spent: bool,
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

    /// Record a direct or programmatic navigation; any preserved query clears
    /// and #221 fallback arming disarms (only explicit address-bar Navigate
    /// submissions arm the fallback).
    pub fn navigate(&mut self, url: String) {
        self.active_search = None;
        self.detached_search = None;
        self.pending_fallback = None;
        self.loaded_url = url;
    }

    /// #221: record an explicit address-bar submission that classified as
    /// Navigate. Arms the one-shot Google-search fallback with the original
    /// typed string unless the fallback has already fired on this tab.
    pub fn submit_navigate(&mut self, typed: &str, url: String) {
        // A local path always arms: its failure is only reported.
        let local = url.starts_with("file:");
        self.navigate(url);
        if local || !self.fallback_spent {
            self.pending_fallback = Some(typed.trim().to_string());
        }
    }

    /// Whether a load failure would still be answered with the fallback.
    pub fn is_pending_fallback(&self) -> bool {
        self.pending_fallback.is_some()
    }

    /// #221: resolve a reported WebKit provisional/committed navigation
    /// failure. Falls back once to a Google search of the original typed
    /// string; the fallback navigation never re-arms.
    pub fn navigation_failed(&mut self) -> NavigationFailureOutcome {
        let Some(query) = self.pending_fallback.take() else {
            return NavigationFailureOutcome::NoPendingFallback;
        };
        // Never send a local path to a search engine.
        if self.loaded_url.starts_with("file:") {
            return NavigationFailureOutcome::LocalFailure { query };
        }
        self.fallback_spent = true;
        NavigationFailureOutcome::FallbackSearch {
            url: crate::address_bar::search_url(&query),
            query,
        }
    }

    /// The address gave no page: it became a download, or its load was not
    /// allowed. Nothing failed, so nothing is searched for, and the tab is
    /// back at the page it still shows.
    pub fn no_page(&mut self) {
        self.pending_fallback = None;
        self.loaded_url = self.committed_url.clone();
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
        // A committed load is a genuine navigation; #221 arming clears.
        self.pending_fallback = None;
        self.committed_url = url.clone();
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

#[cfg(test)]
mod local_load_tests {
    use super::*;

    #[test]
    fn a_failed_local_load_is_reported_and_never_searched() {
        let mut nav = BrowserTabNav::new();
        nav.submit_navigate("example.invalid", "https://example.invalid/".into());
        assert!(matches!(
            nav.navigation_failed(),
            NavigationFailureOutcome::FallbackSearch { .. }
        ));
        // Even after the one-shot search fallback is spent.
        nav.submit_navigate("/nope.html", "file:///nope.html".into());
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::LocalFailure {
                query: "/nope.html".into()
            }
        );
    }

    #[test]
    fn a_download_is_never_searched_and_keeps_the_page() {
        let mut nav = BrowserTabNav::new();
        nav.page_loaded("https://example.com/".into());
        let file = "https://example.com/private/a.bin?token=1";
        nav.submit_navigate(file, file.into());
        nav.no_page();
        assert_eq!(
            nav.navigation_failed(),
            NavigationFailureOutcome::NoPendingFallback
        );
        assert_eq!(nav.persisted_url(), "https://example.com/");
        // The next address still has its fallback.
        nav.submit_navigate("nowhere.invalid", "https://nowhere.invalid/".into());
        assert!(nav.is_pending_fallback());
    }
}
