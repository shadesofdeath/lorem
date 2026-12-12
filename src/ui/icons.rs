//! Icon geometries (§7.8): 16×16 design grid, single colour, drawn with Direct2D.

use crate::sys::d2d::PathCmd::{Close, Cubic, Line, Move};
use crate::sys::d2d::Shape;

pub const STOP: &[Shape] = &[Shape::Rect {
    x: 3.0,
    y: 3.0,
    w: 10.0,
    h: 10.0,
}];

pub const PLAY: &[Shape] = &[Shape::Path {
    cmds: &[Move(4.0, 2.5), Line(4.0, 13.5), Line(13.0, 8.0), Close],
    stroke: 0.0,
}];

pub const PAUSE: &[Shape] = &[
    Shape::Rect {
        x: 3.5,
        y: 3.0,
        w: 3.0,
        h: 10.0,
    },
    Shape::Rect {
        x: 9.5,
        y: 3.0,
        w: 3.0,
        h: 10.0,
    },
];

pub const PREVIOUS: &[Shape] = &[
    Shape::Rect {
        x: 3.0,
        y: 3.0,
        w: 2.0,
        h: 10.0,
    },
    Shape::Path {
        cmds: &[Move(13.0, 3.0), Line(13.0, 13.0), Line(6.0, 8.0), Close],
        stroke: 0.0,
    },
];

pub const NEXT: &[Shape] = &[
    Shape::Path {
        cmds: &[Move(3.0, 3.0), Line(3.0, 13.0), Line(10.0, 8.0), Close],
        stroke: 0.0,
    },
    Shape::Rect {
        x: 11.0,
        y: 3.0,
        w: 2.0,
        h: 10.0,
    },
];

pub const RANDOM: &[Shape] = &[
    Shape::RectOutline {
        x: 2.5,
        y: 2.5,
        w: 11.0,
        h: 11.0,
        stroke: 1.0,
    },
    Shape::Circle {
        cx: 5.5,
        cy: 5.5,
        r: 1.2,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 8.0,
        cy: 8.0,
        r: 1.2,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 10.5,
        cy: 10.5,
        r: 1.2,
        stroke: 0.0,
    },
];

/// Speaker body + 1.2 px arc. The arc `c0.9 0.7 1.4 1.6 1.4 2.5 s-0.5 1.8 -1.4 2.5`
/// is converted to absolute cubic segments.
pub const VOLUME: &[Shape] = &[
    Shape::Path {
        cmds: &[
            Move(2.0, 6.0),
            Line(5.0, 6.0),
            Line(9.0, 3.0),
            Line(9.0, 13.0),
            Line(5.0, 10.0),
            Line(2.0, 10.0),
            Close,
        ],
        stroke: 0.0,
    },
    Shape::Path {
        cmds: &[
            Move(11.0, 5.5),
            Cubic(11.9, 6.2, 12.4, 7.1, 12.4, 8.0),
            Cubic(12.4, 8.9, 11.9, 9.8, 11.0, 10.5),
        ],
        stroke: 1.2,
    },
];

/// Combo arrow / expanded tree node.
pub const CHEVRON_DOWN: &[Shape] = &[Shape::Path {
    cmds: &[Move(4.5, 6.5), Line(8.0, 10.0), Line(11.5, 6.5)],
    stroke: 1.2,
}];

/// Collapsed tree node / submenu arrow.
pub const CHEVRON_RIGHT: &[Shape] = &[Shape::Path {
    cmds: &[Move(6.5, 4.5), Line(10.0, 8.0), Line(6.5, 11.5)],
    stroke: 1.2,
}];

pub const SEARCH: &[Shape] = &[
    Shape::Circle {
        cx: 7.0,
        cy: 7.0,
        r: 4.5,
        stroke: 1.2,
    },
    Shape::Path {
        cmds: &[Move(10.3, 10.3), Line(14.0, 14.0)],
        stroke: 1.2,
    },
];

pub const MARK_PLAYING: &[Shape] = &[Shape::Path {
    cmds: &[Move(5.0, 4.0), Line(5.0, 12.0), Line(12.0, 8.0), Close],
    stroke: 0.0,
}];

pub const MARK_PAUSED: &[Shape] = &[
    Shape::Rect {
        x: 5.0,
        y: 4.0,
        w: 2.0,
        h: 8.0,
    },
    Shape::Rect {
        x: 9.0,
        y: 4.0,
        w: 2.0,
        h: 8.0,
    },
];

/// 7×4 sort arrows.
pub const SORT_ASC: &[Shape] = &[Shape::Path {
    cmds: &[Move(0.0, 4.0), Line(3.5, 0.0), Line(7.0, 4.0), Close],
    stroke: 0.0,
}];

pub const SORT_DESC: &[Shape] = &[Shape::Path {
    cmds: &[Move(0.0, 0.0), Line(7.0, 0.0), Line(3.5, 4.0), Close],
    stroke: 0.0,
}];

/// 12×12 size grip.
pub const SIZE_GRIP: &[Shape] = &[
    Shape::Rect {
        x: 9.0,
        y: 9.0,
        w: 2.0,
        h: 2.0,
    },
    Shape::Rect {
        x: 9.0,
        y: 5.0,
        w: 2.0,
        h: 2.0,
    },
    Shape::Rect {
        x: 5.0,
        y: 9.0,
        w: 2.0,
        h: 2.0,
    },
    Shape::Rect {
        x: 9.0,
        y: 1.0,
        w: 2.0,
        h: 2.0,
    },
    Shape::Rect {
        x: 5.0,
        y: 5.0,
        w: 2.0,
        h: 2.0,
    },
    Shape::Rect {
        x: 1.0,
        y: 9.0,
        w: 2.0,
        h: 2.0,
    },
];

/// Menu / combo check mark (16×16 grid).
pub const CHECK: &[Shape] = &[Shape::Path {
    cmds: &[Move(3.5, 8.0), Line(6.5, 11.0), Line(12.5, 5.0)],
    stroke: 1.2,
}];

/// Checkbox tick inside a 13×13 box, 1.5 px line.
pub const CHECKBOX_TICK: &[Shape] = &[Shape::Path {
    cmds: &[Move(2.5, 6.5), Line(5.2, 9.2), Line(10.5, 3.8)],
    stroke: 1.5,
}];

/// Application logo: filled square (draw in the theme colour)…
pub const LOGO_SQUARE: &[Shape] = &[Shape::Rect {
    x: 1.0,
    y: 1.0,
    w: 14.0,
    h: 14.0,
}];

/// …and the "L" in the contrasting colour.
pub const LOGO_L: &[Shape] = &[Shape::Path {
    cmds: &[
        Move(5.0, 4.0),
        Line(6.6, 4.0),
        Line(6.6, 10.4),
        Line(11.0, 10.4),
        Line(11.0, 12.0),
        Line(5.0, 12.0),
        Close,
    ],
    stroke: 0.0,
}];
