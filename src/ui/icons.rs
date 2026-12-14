//! Icon geometries (§7.8): 16×16 design grid, single colour, drawn with Direct2D.
//!
//! Fluent-style glyphs (Faz 18): filled, softly rounded shapes; line glyphs
//! (chevrons, checks, sound waves) are filled outlines with round caps and
//! joins, so every glyph is drawn the same way and keeps one weight. Straight
//! edges sit on whole pixels of the 16 px grid. The outlines were generated
//! from rounded polygons (corner arcs as cubic Béziers); holes wind the other
//! way (the fill mode is non-zero).

use crate::sys::d2d::PathCmd::{self, Close, Cubic, Line, Move};
use crate::sys::d2d::Shape;

/// Rounded square 10×10, corner radius 2.
pub const STOP: &[Shape] = &[Shape::Path {
    cmds: STOP_PATH,
    stroke: 0.0,
}];

const STOP_PATH: &[PathCmd] = &[
    Move(5.0, 3.0),
    Line(11.0, 3.0),
    Cubic(12.105, 3.0, 13.0, 3.895, 13.0, 5.0),
    Line(13.0, 11.0),
    Cubic(13.0, 12.105, 12.105, 13.0, 11.0, 13.0),
    Line(5.0, 13.0),
    Cubic(3.895, 13.0, 3.0, 12.105, 3.0, 11.0),
    Line(3.0, 5.0),
    Cubic(3.0, 3.895, 3.895, 3.0, 5.0, 3.0),
    Close,
];

/// Rounded triangle, 13 px tall (a triangle needs more height than the
/// square to look as large).
pub const PLAY: &[Shape] = &[Shape::Path {
    cmds: PLAY_PATH,
    stroke: 0.0,
}];

const PLAY_PATH: &[PathCmd] = &[
    Move(6.61, 3.155),
    Line(12.252, 6.733),
    Cubic(13.181, 7.322, 13.181, 8.678, 12.252, 9.267),
    Line(6.61, 12.845),
    Cubic(5.479, 13.562, 4.0, 12.749, 4.0, 11.409),
    Line(4.0, 4.591),
    Cubic(4.0, 3.251, 5.479, 2.438, 6.61, 3.155),
    Close,
];

/// Two rounded bars 3×10.
pub const PAUSE: &[Shape] = &[Shape::Path {
    cmds: PAUSE_PATH,
    stroke: 0.0,
}];

const PAUSE_PATH: &[PathCmd] = &[
    Move(5.0, 3.0),
    Line(6.0, 3.0),
    Cubic(6.552, 3.0, 7.0, 3.448, 7.0, 4.0),
    Line(7.0, 12.0),
    Cubic(7.0, 12.552, 6.552, 13.0, 6.0, 13.0),
    Line(5.0, 13.0),
    Cubic(4.448, 13.0, 4.0, 12.552, 4.0, 12.0),
    Line(4.0, 4.0),
    Cubic(4.0, 3.448, 4.448, 3.0, 5.0, 3.0),
    Close,
    Move(10.0, 3.0),
    Line(11.0, 3.0),
    Cubic(11.552, 3.0, 12.0, 3.448, 12.0, 4.0),
    Line(12.0, 12.0),
    Cubic(12.0, 12.552, 11.552, 13.0, 11.0, 13.0),
    Line(10.0, 13.0),
    Cubic(9.448, 13.0, 9.0, 12.552, 9.0, 12.0),
    Line(9.0, 4.0),
    Cubic(9.0, 3.448, 9.448, 3.0, 10.0, 3.0),
    Close,
];

/// Rounded bar + rounded triangle pointing left.
pub const PREVIOUS: &[Shape] = &[Shape::Path {
    cmds: PREVIOUS_PATH,
    stroke: 0.0,
}];

const PREVIOUS_PATH: &[PathCmd] = &[
    Move(4.0, 3.0),
    Line(4.0, 3.0),
    Cubic(4.552, 3.0, 5.0, 3.448, 5.0, 4.0),
    Line(5.0, 12.0),
    Cubic(5.0, 12.552, 4.552, 13.0, 4.0, 13.0),
    Line(4.0, 13.0),
    Cubic(3.448, 13.0, 3.0, 12.552, 3.0, 12.0),
    Line(3.0, 4.0),
    Cubic(3.0, 3.448, 3.448, 3.0, 4.0, 3.0),
    Close,
    Move(13.0, 5.242),
    Line(13.0, 10.758),
    Cubic(13.0, 11.716, 11.932, 12.288, 11.134, 11.756),
    Line(6.873, 8.915),
    Cubic(6.22, 8.48, 6.22, 7.52, 6.873, 7.085),
    Line(11.134, 4.244),
    Cubic(11.932, 3.712, 13.0, 4.284, 13.0, 5.242),
    Close,
];

/// Rounded triangle pointing right + rounded bar.
pub const NEXT: &[Shape] = &[Shape::Path {
    cmds: NEXT_PATH,
    stroke: 0.0,
}];

const NEXT_PATH: &[PathCmd] = &[
    Move(4.866, 4.244),
    Line(9.127, 7.085),
    Cubic(9.78, 7.52, 9.78, 8.48, 9.127, 8.915),
    Line(4.866, 11.756),
    Cubic(4.068, 12.288, 3.0, 11.716, 3.0, 10.758),
    Line(3.0, 5.242),
    Cubic(3.0, 4.284, 4.068, 3.712, 4.866, 4.244),
    Close,
    Move(12.0, 3.0),
    Line(12.0, 3.0),
    Cubic(12.552, 3.0, 13.0, 3.448, 13.0, 4.0),
    Line(13.0, 12.0),
    Cubic(13.0, 12.552, 12.552, 13.0, 12.0, 13.0),
    Line(12.0, 13.0),
    Cubic(11.448, 13.0, 11.0, 12.552, 11.0, 12.0),
    Line(11.0, 4.0),
    Cubic(11.0, 3.448, 11.448, 3.0, 12.0, 3.0),
    Close,
];

/// Random track: a die (rounded outline, 1.25 px) showing four pips.
pub const RANDOM: &[Shape] = &[
    Shape::Path {
        cmds: RANDOM_RING_PATH,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 6.0,
        cy: 6.0,
        r: 1.1,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 10.0,
        cy: 6.0,
        r: 1.1,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 6.0,
        cy: 10.0,
        r: 1.1,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 10.0,
        cy: 10.0,
        r: 1.1,
        stroke: 0.0,
    },
];

const RANDOM_RING_PATH: &[PathCmd] = &[
    Move(5.0, 2.0),
    Line(11.0, 2.0),
    Cubic(12.657, 2.0, 14.0, 3.343, 14.0, 5.0),
    Line(14.0, 11.0),
    Cubic(14.0, 12.657, 12.657, 14.0, 11.0, 14.0),
    Line(5.0, 14.0),
    Cubic(3.343, 14.0, 2.0, 12.657, 2.0, 11.0),
    Line(2.0, 5.0),
    Cubic(2.0, 3.343, 3.343, 2.0, 5.0, 2.0),
    Close,
    Move(5.0, 12.75),
    Line(11.0, 12.75),
    Cubic(11.966, 12.75, 12.75, 11.966, 12.75, 11.0),
    Line(12.75, 5.0),
    Cubic(12.75, 4.034, 11.966, 3.25, 11.0, 3.25),
    Line(5.0, 3.25),
    Cubic(4.034, 3.25, 3.25, 4.034, 3.25, 5.0),
    Line(3.25, 11.0),
    Cubic(3.25, 11.966, 4.034, 12.75, 5.0, 12.75),
    Close,
];

/// Volume, high: speaker + two sound waves (round caps).
pub const VOLUME: &[Shape] = &[
    Shape::Path {
        cmds: SPEAKER_PATH,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: WAVE1_PATH,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: WAVE2_PATH,
        stroke: 0.0,
    },
];

/// Volume, low: speaker + one wave.
pub const VOLUME_LOW: &[Shape] = &[
    Shape::Path {
        cmds: SPEAKER_PATH,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: WAVE1_PATH,
        stroke: 0.0,
    },
];

/// Volume at zero (muted): speaker + a small cross.
pub const VOLUME_MUTE: &[Shape] = &[
    Shape::Path {
        cmds: SPEAKER_PATH,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: MUTE_X_PATH,
        stroke: 0.0,
    },
];

const SPEAKER_PATH: &[PathCmd] = &[
    Move(3.0, 5.0),
    Line(5.0, 5.0),
    Line(8.5, 2.5),
    Line(8.4, 2.5),
    Cubic(8.731, 2.5, 9.0, 2.769, 9.0, 3.1),
    Line(9.0, 12.9),
    Cubic(9.0, 13.231, 8.731, 13.5, 8.4, 13.5),
    Line(8.5, 13.5),
    Line(5.0, 11.0),
    Line(3.0, 11.0),
    Cubic(2.448, 11.0, 2.0, 10.552, 2.0, 10.0),
    Line(2.0, 6.0),
    Cubic(2.0, 5.448, 2.448, 5.0, 3.0, 5.0),
    Close,
];

const WAVE1_PATH: &[PathCmd] = &[
    Move(11.089, 5.51),
    Cubic(11.825, 6.128, 12.25, 7.039, 12.25, 8.0),
    Cubic(12.25, 8.961, 11.825, 9.872, 11.089, 10.49),
    Cubic(10.814, 10.72, 10.404, 10.685, 10.173, 10.41),
    Cubic(9.943, 10.135, 9.978, 9.725, 10.253, 9.494),
    Cubic(10.695, 9.123, 10.95, 8.576, 10.95, 8.0),
    Cubic(10.95, 7.424, 10.695, 6.877, 10.253, 6.506),
    Cubic(9.978, 6.275, 9.943, 5.865, 10.173, 5.59),
    Cubic(10.404, 5.315, 10.814, 5.28, 11.089, 5.51),
    Close,
];

const WAVE2_PATH: &[PathCmd] = &[
    Move(12.478, 3.548),
    Cubic(13.849, 4.619, 14.65, 6.261, 14.65, 8.0),
    Cubic(14.65, 9.739, 13.849, 11.381, 12.478, 12.452),
    Cubic(12.196, 12.673, 11.787, 12.623, 11.566, 12.34),
    Cubic(11.345, 12.057, 11.395, 11.649, 11.678, 11.428),
    Cubic(12.733, 10.603, 13.35, 9.339, 13.35, 8.0),
    Cubic(13.35, 6.661, 12.733, 5.397, 11.678, 4.572),
    Cubic(11.395, 4.351, 11.345, 3.943, 11.566, 3.66),
    Cubic(11.787, 3.377, 12.196, 3.327, 12.478, 3.548),
    Close,
];

const MUTE_X_PATH: &[PathCmd] = &[
    Move(11.71, 5.79),
    Line(14.71, 8.79),
    Cubic(14.963, 9.044, 14.963, 9.456, 14.71, 9.71),
    Cubic(14.456, 9.963, 14.044, 9.963, 13.79, 9.71),
    Line(10.79, 6.71),
    Cubic(10.537, 6.456, 10.537, 6.044, 10.79, 5.79),
    Cubic(11.044, 5.537, 11.456, 5.537, 11.71, 5.79),
    Close,
    Move(14.71, 6.71),
    Line(11.71, 9.71),
    Cubic(11.456, 9.963, 11.044, 9.963, 10.79, 9.71),
    Cubic(10.537, 9.456, 10.537, 9.044, 10.79, 8.79),
    Line(13.79, 5.79),
    Cubic(14.044, 5.537, 14.456, 5.537, 14.71, 5.79),
    Cubic(14.963, 6.044, 14.963, 6.456, 14.71, 6.71),
    Close,
];

/// Combo arrow / expanded tree node (1.25 px, round caps and join).
pub const CHEVRON_DOWN: &[Shape] = &[Shape::Path {
    cmds: CHEVRON_DOWN_PATH,
    stroke: 0.0,
}];

const CHEVRON_DOWN_PATH: &[PathCmd] = &[
    Move(4.942, 5.808),
    Line(8.0, 8.866),
    Line(11.058, 5.808),
    Cubic(11.302, 5.564, 11.698, 5.564, 11.942, 5.808),
    Cubic(12.186, 6.052, 12.186, 6.448, 11.942, 6.692),
    Line(8.442, 10.192),
    Cubic(8.198, 10.436, 7.802, 10.436, 7.558, 10.192),
    Line(4.058, 6.692),
    Cubic(3.814, 6.448, 3.814, 6.052, 4.058, 5.808),
    Cubic(4.302, 5.564, 4.698, 5.564, 4.942, 5.808),
    Close,
];

/// Collapsed tree node / submenu arrow.
pub const CHEVRON_RIGHT: &[Shape] = &[Shape::Path {
    cmds: CHEVRON_RIGHT_PATH,
    stroke: 0.0,
}];

const CHEVRON_RIGHT_PATH: &[PathCmd] = &[
    Move(6.692, 4.058),
    Line(10.192, 7.558),
    Cubic(10.436, 7.802, 10.436, 8.198, 10.192, 8.442),
    Line(6.692, 11.942),
    Cubic(6.448, 12.186, 6.052, 12.186, 5.808, 11.942),
    Cubic(5.564, 11.698, 5.564, 11.302, 5.808, 11.058),
    Line(8.866, 8.0),
    Line(5.808, 4.942),
    Cubic(5.564, 4.698, 5.564, 4.302, 5.808, 4.058),
    Cubic(6.052, 3.814, 6.448, 3.814, 6.692, 4.058),
    Close,
];

/// Magnifier: 1.2 px ring + 1.5 px handle.
pub const SEARCH: &[Shape] = &[
    Shape::Path {
        cmds: SEARCH_RING_PATH,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: SEARCH_HANDLE_PATH,
        stroke: 0.0,
    },
];

const SEARCH_RING_PATH: &[PathCmd] = &[
    Move(12.1, 7.0),
    Cubic(12.1, 9.817, 9.817, 12.1, 7.0, 12.1),
    Cubic(4.183, 12.1, 1.9, 9.817, 1.9, 7.0),
    Cubic(1.9, 4.183, 4.183, 1.9, 7.0, 1.9),
    Cubic(9.817, 1.9, 12.1, 4.183, 12.1, 7.0),
    Close,
    Move(10.9, 7.0),
    Cubic(10.9, 4.846, 9.154, 3.1, 7.0, 3.1),
    Cubic(4.846, 3.1, 3.1, 4.846, 3.1, 7.0),
    Cubic(3.1, 9.154, 4.846, 10.9, 7.0, 10.9),
    Cubic(9.154, 10.9, 10.9, 9.154, 10.9, 7.0),
    Close,
];

const SEARCH_HANDLE_PATH: &[PathCmd] = &[
    Move(10.93, 9.87),
    Line(14.03, 12.97),
    Cubic(14.323, 13.263, 14.323, 13.737, 14.03, 14.03),
    Cubic(13.737, 14.323, 13.263, 14.323, 12.97, 14.03),
    Line(9.87, 10.93),
    Cubic(9.577, 10.637, 9.577, 10.163, 9.87, 9.87),
    Cubic(10.163, 9.577, 10.637, 9.577, 10.93, 9.87),
    Close,
];

/// Playing row marker.
pub const MARK_PLAYING: &[Shape] = &[Shape::Path {
    cmds: MARK_PLAYING_PATH,
    stroke: 0.0,
}];

const MARK_PLAYING_PATH: &[PathCmd] = &[
    Move(6.817, 4.59),
    Line(10.928, 7.057),
    Cubic(11.64, 7.484, 11.64, 8.516, 10.928, 8.943),
    Line(6.817, 11.41),
    Cubic(6.018, 11.889, 5.0, 11.313, 5.0, 10.381),
    Line(5.0, 5.619),
    Cubic(5.0, 4.687, 6.018, 4.111, 6.817, 4.59),
    Close,
];

/// Paused row marker.
pub const MARK_PAUSED: &[Shape] = &[Shape::Path {
    cmds: MARK_PAUSED_PATH,
    stroke: 0.0,
}];

const MARK_PAUSED_PATH: &[PathCmd] = &[
    Move(5.8, 4.0),
    Line(6.2, 4.0),
    Cubic(6.642, 4.0, 7.0, 4.358, 7.0, 4.8),
    Line(7.0, 11.2),
    Cubic(7.0, 11.642, 6.642, 12.0, 6.2, 12.0),
    Line(5.8, 12.0),
    Cubic(5.358, 12.0, 5.0, 11.642, 5.0, 11.2),
    Line(5.0, 4.8),
    Cubic(5.0, 4.358, 5.358, 4.0, 5.8, 4.0),
    Close,
    Move(9.8, 4.0),
    Line(10.2, 4.0),
    Cubic(10.642, 4.0, 11.0, 4.358, 11.0, 4.8),
    Line(11.0, 11.2),
    Cubic(11.0, 11.642, 10.642, 12.0, 10.2, 12.0),
    Line(9.8, 12.0),
    Cubic(9.358, 12.0, 9.0, 11.642, 9.0, 11.2),
    Line(9.0, 4.8),
    Cubic(9.0, 4.358, 9.358, 4.0, 9.8, 4.0),
    Close,
];

/// 7×4 sort arrows (slightly rounded).
pub const SORT_ASC: &[Shape] = &[Shape::Path {
    cmds: SORT_ASC_PATH,
    stroke: 0.0,
}];

const SORT_ASC_PATH: &[PathCmd] = &[
    Move(0.871, 3.005),
    Line(3.048, 0.516),
    Cubic(3.288, 0.243, 3.712, 0.243, 3.952, 0.516),
    Line(6.129, 3.005),
    Cubic(6.469, 3.393, 6.193, 4.0, 5.678, 4.0),
    Line(1.322, 4.0),
    Cubic(0.807, 4.0, 0.531, 3.393, 0.871, 3.005),
    Close,
];

pub const SORT_DESC: &[Shape] = &[Shape::Path {
    cmds: SORT_DESC_PATH,
    stroke: 0.0,
}];

const SORT_DESC_PATH: &[PathCmd] = &[
    Move(1.322, 0.0),
    Line(5.678, 0.0),
    Cubic(6.193, 0.0, 6.469, 0.607, 6.129, 0.995),
    Line(3.952, 3.484),
    Cubic(3.712, 3.757, 3.288, 3.757, 3.048, 3.484),
    Line(0.871, 0.995),
    Cubic(0.531, 0.607, 0.807, 0.0, 1.322, 0.0),
    Close,
];

/// 12×12 size grip: six round dots.
pub const SIZE_GRIP: &[Shape] = &[
    Shape::Circle {
        cx: 10.0,
        cy: 10.0,
        r: 1.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 10.0,
        cy: 6.0,
        r: 1.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 6.0,
        cy: 10.0,
        r: 1.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 10.0,
        cy: 2.0,
        r: 1.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 6.0,
        cy: 6.0,
        r: 1.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 2.0,
        cy: 10.0,
        r: 1.0,
        stroke: 0.0,
    },
];

/// Menu / combo check mark (16×16 grid, 1.3 px, round caps and join).
pub const CHECK: &[Shape] = &[Shape::Path {
    cmds: CHECK_PATH,
    stroke: 0.0,
}];

const CHECK_PATH: &[PathCmd] = &[
    Move(4.21, 7.79),
    Line(6.5, 10.081),
    Line(11.79, 4.79),
    Cubic(12.044, 4.537, 12.456, 4.537, 12.71, 4.79),
    Cubic(12.963, 5.044, 12.963, 5.456, 12.71, 5.71),
    Line(6.96, 11.46),
    Cubic(6.706, 11.713, 6.294, 11.713, 6.04, 11.46),
    Line(3.29, 8.71),
    Cubic(3.037, 8.456, 3.037, 8.044, 3.29, 7.79),
    Cubic(3.544, 7.537, 3.956, 7.537, 4.21, 7.79),
    Close,
];

/// Checkbox tick inside a 13×13 box, 1.5 px.
pub const CHECKBOX_TICK: &[Shape] = &[Shape::Path {
    cmds: CHECKBOX_TICK_PATH,
    stroke: 0.0,
}];

const CHECKBOX_TICK_PATH: &[PathCmd] = &[
    Move(3.53, 6.22),
    Line(5.4, 8.089),
    Line(9.67, 3.82),
    Cubic(9.963, 3.527, 10.437, 3.527, 10.73, 3.82),
    Cubic(11.023, 4.113, 11.023, 4.587, 10.73, 4.88),
    Line(5.93, 9.68),
    Cubic(5.637, 9.973, 5.163, 9.973, 4.87, 9.68),
    Line(2.47, 7.28),
    Cubic(2.177, 6.987, 2.177, 6.513, 2.47, 6.22),
    Cubic(2.763, 5.927, 3.237, 5.927, 3.53, 6.22),
    Close,
];

/// A playlist in the playlist manager (Faz 40): three 1.5 px lines, the last
/// short, and a play triangle beside it.
pub const PLAYLIST: &[Shape] = &[Shape::Path {
    cmds: PLAYLIST_PATH,
    stroke: 0.0,
}];

const PLAYLIST_PATH: &[PathCmd] = &[
    Move(2.75, 3.0),
    Line(13.25, 3.0),
    Cubic(13.664, 3.0, 14.0, 3.336, 14.0, 3.75),
    Cubic(14.0, 4.164, 13.664, 4.5, 13.25, 4.5),
    Line(2.75, 4.5),
    Cubic(2.336, 4.5, 2.0, 4.164, 2.0, 3.75),
    Cubic(2.0, 3.336, 2.336, 3.0, 2.75, 3.0),
    Close,
    Move(2.75, 7.0),
    Line(13.25, 7.0),
    Cubic(13.664, 7.0, 14.0, 7.336, 14.0, 7.75),
    Cubic(14.0, 8.164, 13.664, 8.5, 13.25, 8.5),
    Line(2.75, 8.5),
    Cubic(2.336, 8.5, 2.0, 8.164, 2.0, 7.75),
    Cubic(2.0, 7.336, 2.336, 7.0, 2.75, 7.0),
    Close,
    Move(2.75, 11.0),
    Line(6.75, 11.0),
    Cubic(7.164, 11.0, 7.5, 11.336, 7.5, 11.75),
    Cubic(7.5, 12.164, 7.164, 12.5, 6.75, 12.5),
    Line(2.75, 12.5),
    Cubic(2.336, 12.5, 2.0, 12.164, 2.0, 11.75),
    Cubic(2.0, 11.336, 2.336, 11.0, 2.75, 11.0),
    Close,
    Move(10.06, 9.145),
    Line(13.55, 11.155),
    Cubic(14.01, 11.42, 14.01, 12.08, 13.55, 12.345),
    Line(10.06, 14.355),
    Cubic(9.6, 14.62, 9.0, 14.29, 9.0, 13.76),
    Line(9.0, 9.74),
    Cubic(9.0, 9.21, 9.6, 8.88, 10.06, 9.145),
    Close,
];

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

// ----- toolbar items (Faz 41) ------------------------------------------------
// Line glyphs stroked at about the weight of the magnifier (1.2–1.5 px, round
// caps and joins), filled parts as the transport glyphs.

/// Line width of the toolbar item glyphs.
const TOOL_STROKE: f32 = 1.5;

/// Play / Pause: a small triangle and two bars.
pub const TOOL_PLAY_PAUSE: &[Shape] = &[
    Shape::Path {
        cmds: PLAY_PAUSE_TRIANGLE,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: PLAY_PAUSE_TRIANGLE,
        stroke: 1.0,
    },
    Shape::Path {
        cmds: &[Move(10.5, 4.0), Line(10.5, 12.0)],
        stroke: 1.75,
    },
    Shape::Path {
        cmds: &[Move(13.75, 4.0), Line(13.75, 12.0)],
        stroke: 1.75,
    },
];

const PLAY_PAUSE_TRIANGLE: &[PathCmd] = &[Move(2.5, 4.0), Line(8.0, 8.0), Line(2.5, 12.0), Close];

/// Previous playlist: a list with a chevron pointing left.
pub const TOOL_PREVIOUS_PLAYLIST: &[Shape] = &[
    Shape::Path {
        cmds: &[Move(4.5, 5.0), Line(2.0, 8.0), Line(4.5, 11.0)],
        stroke: TOOL_STROKE,
    },
    Shape::Path {
        cmds: &[
            Move(7.5, 4.5),
            Line(14.0, 4.5),
            Move(7.5, 8.0),
            Line(14.0, 8.0),
            Move(7.5, 11.5),
            Line(14.0, 11.5),
        ],
        stroke: TOOL_STROKE,
    },
];

/// Next playlist: a list with a chevron pointing right.
pub const TOOL_NEXT_PLAYLIST: &[Shape] = &[
    Shape::Path {
        cmds: &[
            Move(2.0, 4.5),
            Line(8.5, 4.5),
            Move(2.0, 8.0),
            Line(8.5, 8.0),
            Move(2.0, 11.5),
            Line(8.5, 11.5),
        ],
        stroke: TOOL_STROKE,
    },
    Shape::Path {
        cmds: &[Move(11.5, 5.0), Line(14.0, 8.0), Line(11.5, 11.0)],
        stroke: TOOL_STROKE,
    },
];

/// Next playback order: two arrows going round.
pub const TOOL_ORDER_CYCLE: &[Shape] = &[Shape::Path {
    cmds: &[
        Move(2.75, 8.0),
        Line(2.75, 6.5),
        Cubic(2.75, 5.257, 3.757, 4.25, 5.0, 4.25),
        Line(12.5, 4.25),
        Move(10.5, 2.25),
        Line(12.5, 4.25),
        Line(10.5, 6.25),
        Move(13.25, 8.0),
        Line(13.25, 9.5),
        Cubic(13.25, 10.743, 12.243, 11.75, 11.0, 11.75),
        Line(3.5, 11.75),
        Move(5.5, 9.75),
        Line(3.5, 11.75),
        Line(5.5, 13.75),
    ],
    stroke: TOOL_STROKE,
}];

/// Stop after current: an arrow running into the stop square.
pub const TOOL_STOP_AFTER: &[Shape] = &[
    Shape::Path {
        cmds: &[
            Move(1.75, 8.0),
            Line(6.25, 8.0),
            Move(4.5, 6.0),
            Line(6.5, 8.0),
            Line(4.5, 10.0),
        ],
        stroke: TOOL_STROKE,
    },
    Shape::Path {
        cmds: &[
            Move(10.0, 4.5),
            Line(13.0, 4.5),
            Cubic(13.828, 4.5, 14.5, 5.172, 14.5, 6.0),
            Line(14.5, 10.0),
            Cubic(14.5, 10.828, 13.828, 11.5, 13.0, 11.5),
            Line(10.0, 11.5),
            Cubic(9.172, 11.5, 8.5, 10.828, 8.5, 10.0),
            Line(8.5, 6.0),
            Cubic(8.5, 5.172, 9.172, 4.5, 10.0, 4.5),
            Close,
        ],
        stroke: 0.0,
    },
];

/// A-B loop: the letters A and B.
pub const TOOL_AB_LOOP: &[Shape] = &[Shape::Path {
    cmds: &[
        Move(1.5, 12.5),
        Line(4.5, 3.5),
        Line(7.5, 12.5),
        Move(2.6, 9.5),
        Line(6.4, 9.5),
        Move(9.5, 8.0),
        Line(12.25, 8.0),
        Cubic(13.493, 8.0, 14.5, 9.007, 14.5, 10.25),
        Cubic(14.5, 11.493, 13.493, 12.5, 12.25, 12.5),
        Line(9.5, 12.5),
        Line(9.5, 3.5),
        Line(11.75, 3.5),
        Cubic(12.993, 3.5, 13.875, 4.507, 13.875, 5.75),
        Cubic(13.875, 6.993, 12.993, 8.0, 11.75, 8.0),
    ],
    stroke: 1.4,
}];

/// Equalizer: three sliders.
pub const TOOL_EQUALIZER: &[Shape] = &[
    Shape::Path {
        cmds: &[
            Move(4.0, 2.5),
            Line(4.0, 13.5),
            Move(8.0, 2.5),
            Line(8.0, 13.5),
            Move(12.0, 2.5),
            Line(12.0, 13.5),
        ],
        stroke: 1.2,
    },
    Shape::Circle {
        cx: 4.0,
        cy: 10.0,
        r: 2.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 8.0,
        cy: 5.5,
        r: 2.0,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 12.0,
        cy: 8.5,
        r: 2.0,
        stroke: 0.0,
    },
];

/// DSP Manager: two blocks of the chain and the signal between them.
pub const TOOL_DSP: &[Shape] = &[
    Shape::RectOutline {
        x: 1.5,
        y: 4.5,
        w: 4.5,
        h: 7.0,
        stroke: 1.2,
    },
    Shape::RectOutline {
        x: 10.0,
        y: 4.5,
        w: 4.5,
        h: 7.0,
        stroke: 1.2,
    },
    Shape::Path {
        cmds: &[
            Move(6.75, 8.0),
            Line(9.0, 8.0),
            Move(7.75, 6.75),
            Line(9.0, 8.0),
            Line(7.75, 9.25),
        ],
        stroke: 1.2,
    },
];

/// Mini player: a window with a small one in its corner.
pub const TOOL_MINI_PLAYER: &[Shape] = &[
    Shape::RectOutline {
        x: 1.5,
        y: 3.0,
        w: 13.0,
        h: 10.0,
        stroke: 1.2,
    },
    Shape::Rect {
        x: 8.0,
        y: 8.0,
        w: 4.5,
        h: 3.0,
    },
];

/// Album grid: four covers.
pub const TOOL_ALBUM_GRID: &[Shape] = &[
    Shape::Rect {
        x: 2.0,
        y: 2.0,
        w: 5.0,
        h: 5.0,
    },
    Shape::Rect {
        x: 9.0,
        y: 2.0,
        w: 5.0,
        h: 5.0,
    },
    Shape::Rect {
        x: 2.0,
        y: 9.0,
        w: 5.0,
        h: 5.0,
    },
    Shape::Rect {
        x: 9.0,
        y: 9.0,
        w: 5.0,
        h: 5.0,
    },
];

/// Lyrics: lines of text and a note.
pub const TOOL_LYRICS: &[Shape] = &[
    Shape::Path {
        cmds: &[
            Move(2.0, 4.5),
            Line(9.0, 4.5),
            Move(2.0, 8.0),
            Line(7.5, 8.0),
            Move(2.0, 11.5),
            Line(6.5, 11.5),
        ],
        stroke: 1.4,
    },
    Shape::Circle {
        cx: 11.0,
        cy: 12.0,
        r: 1.9,
        stroke: 0.0,
    },
    Shape::Path {
        cmds: &[
            Move(12.6, 12.0),
            Line(12.6, 3.25),
            Cubic(13.25, 4.5, 14.5, 5.0, 14.5, 6.75),
        ],
        stroke: 1.3,
    },
];

/// Preferences: a gear.
pub const TOOL_PREFERENCES: &[Shape] = &[
    Shape::Path {
        cmds: GEAR_PATH,
        stroke: 1.2,
    },
    Shape::Circle {
        cx: 8.0,
        cy: 8.0,
        r: 2.1,
        stroke: 1.2,
    },
];

const GEAR_PATH: &[PathCmd] = &[
    Move(12.698, 6.608),
    Line(14.519, 6.968),
    Line(14.519, 9.032),
    Line(12.698, 9.392),
    Line(12.306, 10.338),
    Line(13.340, 11.879),
    Line(11.879, 13.340),
    Line(10.338, 12.306),
    Line(9.392, 12.698),
    Line(9.032, 14.519),
    Line(6.968, 14.519),
    Line(6.608, 12.698),
    Line(5.662, 12.306),
    Line(4.121, 13.340),
    Line(2.660, 11.879),
    Line(3.694, 10.338),
    Line(3.302, 9.392),
    Line(1.481, 9.032),
    Line(1.481, 6.968),
    Line(3.302, 6.608),
    Line(3.694, 5.662),
    Line(2.660, 4.121),
    Line(4.121, 2.660),
    Line(5.662, 3.694),
    Line(6.608, 3.302),
    Line(6.968, 1.481),
    Line(9.032, 1.481),
    Line(9.392, 3.302),
    Line(10.338, 3.694),
    Line(11.879, 2.660),
    Line(13.340, 4.121),
    Line(12.306, 5.662),
    Close,
];

/// The seekbar in the Preferences lists: a track and its thumb.
pub const TOOL_SEEKBAR: &[Shape] = &[
    Shape::Path {
        cmds: &[Move(1.5, 8.0), Line(14.5, 8.0)],
        stroke: TOOL_STROKE,
    },
    Shape::Circle {
        cx: 6.0,
        cy: 8.0,
        r: 2.5,
        stroke: 0.0,
    },
];

/// A separator in the Preferences lists.
pub const TOOL_SEPARATOR: &[Shape] = &[Shape::Path {
    cmds: &[Move(8.0, 2.5), Line(8.0, 13.5)],
    stroke: 1.2,
}];

/// The flexible space in the Preferences lists: arrows to both sides.
pub const TOOL_SPACER: &[Shape] = &[Shape::Path {
    cmds: &[
        Move(2.0, 8.0),
        Line(14.0, 8.0),
        Move(4.25, 5.75),
        Line(2.0, 8.0),
        Line(4.25, 10.25),
        Move(11.75, 5.75),
        Line(14.0, 8.0),
        Line(11.75, 10.25),
    ],
    stroke: 1.3,
}];
