//! Hit targets of the main window (hover, press, clicks).

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Hit {
    #[default]
    None,
    MenuBar(usize),
    /// Toolbar button `i` (`Frame::toolbar.buttons`; Faz 41: any items).
    Button(usize),
    Combo,
    Seek,
    VolumeIcon,
    Volume,
    Tab(usize),
    TabStrip,
    HeaderCell(usize),
    HeaderDivider(usize),
    /// Playlist item index.
    Row(usize),
    /// Group index of the active playlist.
    GroupHeader(usize),
    ListEmpty,
    ScrollThumb,
    ScrollTrack,
    VSplit,
    HSplit,
    /// B: splitter between the playlist and the right pane.
    RightSplit,
    /// Custom layout: splitter between the two panels of the right column (the
    /// left column's is [`Hit::HSplit`]).
    HSplitRight,
    Art,
    Props,
    StatusLeft,
    StatusRight,
    /// The update notice in the status bar (§16): opens the release page.
    UpdateNotice,
    Grip,
    Tree(usize),
    TreeArrow(usize),
    TreeEmpty,
    Search,
    Lyrics,
    LyricsLine(usize),
    /// Filter panel (Faz 32b): the header of list `.0`.
    FilterHeader(usize),
    /// Row `.1` of list `.0` (row 0: All).
    FilterRow(usize, usize),
    /// List `.0` below its last row.
    FilterEmpty(usize),
    /// The scrollbar thumb / track of list `.0`.
    FilterThumb(usize),
    FilterTrack(usize),
    /// The filter panel's search box (Faz 32c), where its EDIT does not cover it.
    FilterSearch,
    /// A visualization panel of the custom layout (Faz 32).
    Vis(crate::ui::vis::VisKind),
    /// The album grid (Faz 35): the custom layout's panel or the centre view,
    /// and the part under the pointer.
    Grid(
        crate::ui::widgets::albumgrid::Place,
        crate::ui::widgets::albumgrid::Part,
    ),
    /// The playlist manager (Faz 40): the part under the pointer.
    Manager(crate::ui::widgets::plman::Part),
    /// The splitter after the docked playlist manager (layouts A and B).
    DockSplit,
}

/// Toolbar button identities in drawing order.
pub const BUTTONS: [Button; 6] = [
    Button::Stop,
    Button::Play,
    Button::Pause,
    Button::Previous,
    Button::Next,
    Button::Random,
];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Button {
    Stop,
    Play,
    Pause,
    Previous,
    Next,
    Random,
}
