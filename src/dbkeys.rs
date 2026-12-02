//! Configurable keys for the database viewer and its text controls.

use crate::keymap::actions;

actions! {
    pub enum DbAction in "db", "A SQLite or PostgreSQL database (leaf open data.db)" {
        Quit = "quit" ["q", "ctrl+c"] "quit",
        Tables = "tables" ["t"] "show or hide the sidebar",
        FocusTables = "focus_tables" ["tab"] "switch focus between the sidebar and grid",
        Previous = "previous_table" ["["] "open the previous table or view",
        Next = "next_table" ["]"] "open the next table or view",
        Schema = "schema" ["i"] "show the selected table's columns",
        Back = "back" ["esc"] "close the current view or clear the selection",
        Sql = "sql" ["x"] "open the SQL drawer with a query for the current table",
        NewSql = "new_sql" ["X"] "start a fresh query for the current table",
        ClearSql = "clear_sql" ["ctrl+u"] "clear the SQL draft",
        Run = "run" ["ctrl+r"] "run the SQL in the drawer",
        InsertColumn = "insert_column" ["ctrl+o"] "insert the selected column name in SQL",
        PreviousPage = "previous_page" ["-"] "load the previous batch of rows",
        NextPage = "next_page" ["+", "="] "load the next batch of rows",
        Refresh = "refresh" ["r"] "refresh the active view now",
        Live = "live" ["L"] "pause or resume live refresh",
        Help = "help" ["?"] "show or close keyboard shortcuts",
        OpenTable = "open_table" ["enter", "right", "l"] "open the highlighted table or view",
        Left = "left" ["h", "left"] "move left in the grid",
        Down = "down" ["j", "down", "enter"] "move down",
        Up = "up" ["k", "up"] "move up",
        Right = "right" ["l", "right"] "move right in the grid",
        SelectLeft = "select_left" ["H", "shift+left"] "extend the selection left",
        SelectDown = "select_down" ["J", "shift+down"] "extend the selection down",
        SelectUp = "select_up" ["K", "shift+up"] "extend the selection up",
        SelectRight = "select_right" ["shift+right"] "extend the selection right",
        RowStart = "row_start" ["0", "home"] "jump to the first column",
        RowEnd = "row_end" ["$", "end"] "jump to the last column",
        Top = "top" ["g", "home"] "jump to the first row or table",
        Bottom = "bottom" ["G", "end"] "jump to the last row or table",
        HalfScreenDown = "half_screen_down" ["ctrl+d"] "move down half a screen",
        HalfScreenUp = "half_screen_up" ["ctrl+u"] "move up half a screen",
        ScreenDown = "screen_down" ["space", "pagedown"] "move down a screen",
        ScreenUp = "screen_up" ["b", "pageup"] "move up a screen",
        Find = "find" ["/", "f"] "find text in the current batch",
        NextMatch = "next_match" ["n"] "find the next match",
        PreviousMatch = "previous_match" ["N"] "find the previous match",
        Wider = "wider" [">"] "widen the column",
        Narrower = "narrower" ["<"] "narrow the column",
        Copy = "copy" ["y"] "copy the selected cells as TSV",
    }
}

actions! {
    pub enum DbInputAction in "db_input", "Typing in the database SQL drawer or find field" {
        Quit = "quit" ["ctrl+c"] "quit while typing",
        Accept = "accept" ["enter"] "add a SQL line, accept a suggestion, or submit a search",
        Backspace = "backspace" ["backspace"] "delete the previous character",
        Delete = "delete" ["delete"] "delete the next character in SQL",
        Left = "left" ["left"] "move left in SQL",
        Right = "right" ["right"] "move right in SQL",
        Up = "up" ["up"] "move to the previous SQL line or suggestion",
        Down = "down" ["down"] "move to the next SQL line or suggestion",
        Home = "home" ["home"] "move to the start of the SQL line",
        End = "end" ["end"] "move to the end of the SQL line",
        Indent = "indent" ["tab"] "indent SQL or accept a suggestion",
    }
}

impl DbAction {
    pub fn grid(self) -> Option<crate::sheetkeys::SheetAction> {
        use crate::sheetkeys::SheetAction as G;
        Some(match self {
            Self::Back => G::Escape,
            Self::Left => G::Left,
            Self::Down => G::Down,
            Self::Up => G::Up,
            Self::Right => G::Right,
            Self::SelectLeft => G::SelectLeft,
            Self::SelectDown => G::SelectDown,
            Self::SelectUp => G::SelectUp,
            Self::SelectRight => G::SelectRight,
            Self::RowStart => G::RowStart,
            Self::RowEnd => G::RowEnd,
            Self::Top => G::Top,
            Self::Bottom => G::Bottom,
            Self::HalfScreenDown => G::HalfScreenDown,
            Self::HalfScreenUp => G::HalfScreenUp,
            Self::ScreenDown => G::ScreenDown,
            Self::ScreenUp => G::ScreenUp,
            Self::Find => G::Find,
            Self::NextMatch => G::NextMatch,
            Self::PreviousMatch => G::PreviousMatch,
            Self::Wider => G::Wider,
            Self::Narrower => G::Narrower,
            Self::Copy => G::Copy,
            _ => return None,
        })
    }
}
