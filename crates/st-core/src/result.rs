//! Result and health status types shared by the provider host and the application.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Loading,
    Ok,
    Empty,
    Partial,
    Busy,
    Cancelled,
    Error,
    Timeout,
    Disabled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Loading => "loading",
            Status::Ok => "ok",
            Status::Empty => "empty",
            Status::Partial => "partial",
            Status::Busy => "busy",
            Status::Cancelled => "cancelled",
            Status::Error => "error",
            Status::Timeout => "timeout",
            Status::Disabled => "disabled",
        }
    }

    /// The health dot colour (RGB) of the sidebar and the Options list.
    pub fn dot_color(self) -> (u8, u8, u8) {
        match self {
            Status::Loading => (90, 170, 255),
            Status::Ok => (80, 230, 150),
            Status::Empty | Status::Partial => (210, 150, 60),
            Status::Busy | Status::Cancelled | Status::Disabled => (120, 120, 120),
            Status::Error | Status::Timeout => (205, 50, 45),
        }
    }
}

/// One provider page with continuation and partial-failure state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page {
    pub rows: Vec<crate::row::Row>,
    pub has_more: bool,
    pub next_offset: Option<u64>,
    pub complete: bool,
    pub errors: Vec<String>,
}

/// What every airlocked call returns. Never a panic.
#[derive(Debug, Clone, PartialEq)]
pub struct CallResult<T> {
    pub status: Status,
    pub data: Option<T>,
    pub message: String,
    pub has_more: Option<bool>,
    pub next_offset: Option<u64>,
    pub complete: bool,
    pub errors: Vec<String>,
}

impl<T> CallResult<T> {
    pub fn new(status: Status) -> Self {
        CallResult { status, data: None, message: String::new(), has_more: None, next_offset: None, complete: true, errors: Vec::new() }
    }

    pub fn ok(&self) -> bool {
        matches!(self.status, Status::Ok | Status::Empty | Status::Partial)
    }
}
