use super::StubDiagnostic;

pub(super) struct StubDiagnostics {
    items: Vec<StubDiagnostic>,
    max_items: usize,
    max_bytes: usize,
    bytes: usize,
    exceeded: bool,
}

impl StubDiagnostics {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            max_items: 100_000,
            max_bytes,
            bytes: 0,
            exceeded: false,
        }
    }

    pub(super) fn push(&mut self, diagnostic: StubDiagnostic) {
        let diagnostic_bytes = diagnostic
            .code
            .len()
            .saturating_add(diagnostic.message.len())
            .saturating_add(diagnostic.path.as_ref().map_or(0, String::len));
        let Some(next_bytes) = self.bytes.checked_add(diagnostic_bytes) else {
            self.exceeded = true;
            return;
        };
        if self.items.len() >= self.max_items || next_bytes > self.max_bytes {
            self.exceeded = true;
            return;
        }
        self.bytes = next_bytes;
        self.items.push(diagnostic);
    }

    pub(super) fn sort(&mut self) {
        self.items.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.line.cmp(&right.line))
                .then(left.column.cmp(&right.column))
                .then(left.code.cmp(&right.code))
                .then(left.message.cmp(&right.message))
        });
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn exceeded(&self) -> bool {
        self.exceeded
    }

    pub(super) fn into_vec(self) -> Vec<StubDiagnostic> {
        self.items
    }
}
