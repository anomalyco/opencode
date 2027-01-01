//! The server's file search state for a session's filter.

/// The server's search for the files a filter names, as Desktop's
/// `gui-plugins/src/file/search-machine.ts` (`FileSearchState`): idle, searching a query (the
/// last results stay listed meanwhile, as its `previous`), or that query's results.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Search {
    #[default]
    Idle,
    Searching { query: String, previous: Vec<String> },
    Ready { query: String, files: Vec<String> },
}

impl Search {
    /// The query asked last, answered or not.
    pub fn asked(&self) -> Option<&str> {
        match self {
            Search::Idle => None,
            Search::Searching { query, .. } | Search::Ready { query, .. } => Some(query),
        }
    }

    /// The files found: the last answer, while the next query loads too.
    pub fn found(&self) -> &[String] {
        match self {
            Search::Idle => &[],
            Search::Searching { previous, .. } => previous,
            Search::Ready { files, .. } => files,
        }
    }

    pub(crate) fn phase(&self) -> u8 { match self { Search::Idle => 0, Search::Searching { .. } => 1, Search::Ready { .. } => 2 } }

    /// Asks for query; false when it was asked already.
    pub(crate) fn ask(&mut self, query: &str) -> bool {
        if self.asked() == Some(query) { return false; }
        let previous = std::mem::take(self).found().to_vec();
        *self = Search::Searching { query: query.to_owned(), previous };
        true
    }

    /// The answer to query; an answer to an earlier query is stale. True when it landed.
    pub(crate) fn answered(&mut self, query: &str, files: Vec<String>) -> bool {
        if !matches!(self, Search::Searching { query: q, .. } if q == query) { return false; }
        *self = Search::Ready { query: query.to_owned(), files };
        true
    }
}
