//! Circle's ASCII `map` command (`tbaMUD/src/asciimap.c`, `do_map`).
//!
//! The map is a fixed canvas of rooms reached from the character's room by
//! unblocked exits. Standard maps draw each room as a three-character cell
//! (`[!]` here, `[.]` inside, `[C]` city, …) with connectors between adjacent
//! rooms; the world-map form draws one character per room on a wider grid.
//! `map <distance> [normal|world]` sets the radius (a negative radius selects
//! the rectangular world-map shape, clamped to 1..12); `map` defaults to 6.
//!
//! One-way exits that do not come back show as `[?]`, as in `MapArea`. The
//! pack has no infravision or holylight, so a dark room's map requires a
//! carried light source, and hidden exits stay hidden. The display omits the
//! C's colour codes (the pack renders plain text).

use mib_core::prelude::*;
use mib_stdlib::content::Sector;
use mib_stdlib::prelude::{Doors, Exits, Item, Location, Room, RoomState, RoomTag};

use crate::content::ZoneFlag;
use crate::dg::host::exit_key;
use crate::dg::out::send_to_char;
use crate::module::TbaContent;
use crate::spells::TbaBuffs;

const CANVAS_HEIGHT: i32 = 19;
const CANVAS_WIDTH: i32 = 51;
const MAX_MAP: i32 = CANVAS_WIDTH;
const MAX_MAP_SIZE: i32 = (CANVAS_WIDTH - 1) / 4;
const MAX_MAP_DIR: usize = 10;
const MAX_MAP_FOLLOW: usize = 10;

const SECT_EMPTY: i32 = 30;
const SECT_STRANGE: i32 = 31;
const SECT_HERE: i32 = 32;

const DOOR_NS: i32 = -1;
const DOOR_EW: i32 = -2;
const DOOR_UP: i32 = -3;
const DOOR_DOWN: i32 = -4;
const DOOR_DIAGNE: i32 = -5;
const DOOR_DIAGNW: i32 = -6;
const VDOOR_NS: i32 = -7;
const VDOOR_EW: i32 = -8;
const DOOR_UP_AND_NE: i32 = -11;
const DOOR_DOWN_AND_SE: i32 = -12;
const DOOR_NONE: i32 = -13;
const NUM_DOOR_TYPES: usize = 13;

const OFFSETS: [[i32; 2]; 10] = [
    [-2, 0],
    [0, 2],
    [2, 0],
    [0, -2],
    [0, 0],
    [0, 0],
    [-2, -2],
    [-2, 2],
    [2, 2],
    [2, -2],
];
const OFFSETS_WORLDMAP: [[i32; 2]; 10] = [
    [-1, 0],
    [0, 1],
    [1, 0],
    [0, -1],
    [0, 0],
    [0, 0],
    [-1, -1],
    [-1, 1],
    [1, 1],
    [1, -1],
];
const DOOR_OFFSETS: [[i32; 2]; 10] = [
    [-1, 0],
    [0, 1],
    [1, 0],
    [0, -1],
    [-1, 1],
    [1, 1],
    [-1, -1],
    [-1, 1],
    [1, 1],
    [1, -1],
];
const DOOR_MARKS: [i32; 10] = [
    DOOR_NS,
    DOOR_EW,
    DOOR_NS,
    DOOR_EW,
    DOOR_UP,
    DOOR_DOWN,
    DOOR_DIAGNW,
    DOOR_DIAGNE,
    DOOR_DIAGNW,
    DOOR_DIAGNE,
];
const VDOOR_MARKS: [i32; 4] = [VDOOR_NS, VDOOR_EW, VDOOR_NS, VDOOR_EW];
const REV_DIR: [usize; 10] = [2, 3, 0, 1, 5, 4, 8, 9, 6, 7];

/// `door_info[]` after colour stripping, indexed by `NUM_DOOR_TYPES + code`.
const DOOR_INFO: [&str; 13] = [
    "   ",  // DOOR_NONE
    "-\\ ", // DOOR_DOWN_AND_SE
    "+/ ",  // DOOR_UP_AND_NE
    " + ",  // VDOOR_DIAGNW
    " + ",  // VDOOR_DIAGNE
    " + ",  // VDOOR_EW
    " + ",  // VDOOR_NS
    " \\ ", // DOOR_DIAGNW
    " / ",  // DOOR_DIAGNE
    "-  ",  // DOOR_DOWN
    "+  ",  // DOOR_UP
    " - ",  // DOOR_EW
    " | ",  // DOOR_NS
];

/// `map_info[]` after colour stripping, indexed by sector / marker.
fn map_symbol(code: i32) -> &'static str {
    match code {
        0 => "[.]",
        1 => "[C]",
        2 => "[,]",
        3 => "[Y]",
        4 => "[m]",
        5 => "[M]",
        6 => "[~]",
        7 => "[=]",
        8 => "[^]",
        9 => "[U]",
        SECT_EMPTY => "   ",
        SECT_STRANGE => "[?]",
        SECT_HERE => "[!]",
        code if code < 0 => usize::try_from(i32::try_from(NUM_DOOR_TYPES).unwrap_or(0) + code)
            .ok()
            .and_then(|i| DOOR_INFO.get(i).copied())
            .unwrap_or("   "),
        _ => "   ",
    }
}

/// `world_map_info[]` after colour stripping.
fn world_symbol(code: i32) -> &'static str {
    match code {
        0 => ".",
        1 => "C",
        2 => ",",
        3 => "Y",
        4 => "m",
        5 => "M",
        6 => "~",
        7 => "=",
        8 => "^",
        9 => "U",
        SECT_EMPTY => " ",
        SECT_STRANGE => "?",
        SECT_HERE => "!",
        _ => " ",
    }
}

fn sector_code(sector: Sector) -> i32 {
    match sector {
        Sector::Inside => 0,
        Sector::City => 1,
        Sector::Field => 2,
        Sector::Forest => 3,
        Sector::Hills => 4,
        Sector::Mountain => 5,
        Sector::WaterSwim => 6,
        Sector::WaterNoSwim => 7,
        Sector::Flying => 8,
        Sector::Underwater => 9,
    }
}

/// The room an exit leads to when the map may draw it: `None` for no exit, a
/// hidden exit (no holylight), a closed/locked door, or a dangling exit.
fn map_exit(world: &World, room: Entity, dir: usize) -> Option<Entity> {
    let key = exit_key(dir)?;
    let exits = world.get::<Exits>(room)?;
    let dest = *exits.map.get(&key)?;
    if exits.hidden.contains(&key) {
        return None;
    }
    let closed = world
        .get::<Doors>(room)
        .and_then(|doors| doors.by_dir.get(&key))
        .map(|door| {
            world
                .get::<RoomState>(room)
                .and_then(|state| state.doors.get(&key))
                .map_or(door.default_closed || door.default_locked, |state| {
                    state.closed || state.locked
                })
        })
        .unwrap_or(false);
    if closed {
        return None;
    }
    // A dangling exit (`to_room == NOWHERE`) stays in the authored exits map
    // with no destination entity; `exits.map` points at the destination room.
    world.get::<Room>(dest).is_some().then_some(dest)
}

/// Whether `room` exists as a reverse exit `rev` pointing somewhere other than
/// `from` (the one-way/maze test in `MapArea`).
fn reverse_goes_elsewhere(world: &World, room: Entity, rev: usize, from: Entity) -> bool {
    let Some(key) = exit_key(rev) else {
        return false;
    };
    world
        .get::<Exits>(room)
        .and_then(|exits| exits.map.get(&key).copied())
        .is_some_and(|dest| dest != from)
}

fn room_is_dark(world: &World, room: Entity) -> bool {
    let Some(data) = world.get::<Room>(room) else {
        return false;
    };
    match world.get::<RoomState>(room) {
        Some(state) => data.effective_flags(state).contains(&RoomTag::Dark),
        None => data.tags.contains(&RoomTag::Dark),
    }
}

fn has_light(world: &World, ch: Entity) -> bool {
    let Some(mut query) = world.try_query::<(&Item, &mib_stdlib::prelude::CarriedBy)>() else {
        return false;
    };
    query.iter(world).any(|(item, carried)| {
        carried.0 == ch
            && item
                .tags
                .contains(&mib_stdlib::content::ItemTag::LightSource)
    })
}

fn is_blind(world: &World, ch: Entity) -> bool {
    let buffed = world.get::<TbaBuffs>(ch).is_some_and(|buffs| {
        buffs
            .buffs
            .iter()
            .any(|buff| buff.source.as_deref() == Some("blindness"))
    });
    if buffed {
        return true;
    }
    world
        .get::<crate::dg::chardata::TbaDgAffects>(ch)
        .is_some_and(|affects| affects.0.iter().any(|affect| affect.bit == Some(1)))
}

/// Whether the room's zone is flagged `ZONE_WORLDMAP`.
fn zone_is_worldmap(world: &World, room: Entity) -> bool {
    let Some(num) = world.get::<Room>(room).map(|room| room.num) else {
        return false;
    };
    world.get_resource::<TbaContent>().is_some_and(|content| {
        content
            .zones
            .values()
            .find(|zone| num >= zone.bot && num <= zone.top)
            .is_some_and(|zone| zone.flags.contains(&ZoneFlag::Worldmap))
    })
}

struct Canvas {
    grid: [[i32; 51]; 51],
    centre_room: Entity,
    worldmap: bool,
}

impl Canvas {
    fn new(centre_room: Entity, worldmap: bool) -> Self {
        let mut grid = [[0i32; 51]; 51];
        for (x, row) in grid.iter_mut().enumerate() {
            for (y, cell) in row.iter_mut().enumerate() {
                // `!(y%2) && !worldmap ? DOOR_NONE : SECT_EMPTY`
                *cell = if x < 51 && y < 51 && y % 2 == 0 && !worldmap {
                    DOOR_NONE
                } else {
                    SECT_EMPTY
                };
            }
        }
        Self {
            grid,
            centre_room,
            worldmap,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn map_area(
        &mut self,
        world: &World,
        room: Entity,
        x: i32,
        y: i32,
        min: i32,
        max: i32,
        xpos: i32,
        ypos: i32,
        ns_size: i32,
        ew_size: i32,
    ) {
        if !(0..MAX_MAP).contains(&x) || !(0..MAX_MAP).contains(&y) {
            return;
        }
        let cell = &mut self.grid[x as usize][y as usize];
        if *cell < 0 {
            return;
        }
        *cell = if room == self.centre_room {
            SECT_HERE
        } else {
            world
                .get::<Room>(room)
                .map_or(SECT_STRANGE, |room| sector_code(room.sector))
        };
        if x < min || y < min || x > max || y > max {
            return;
        }
        for door in 0..MAX_MAP_DIR {
            // Virtual exits: with the C's zero `ns_size`/`ew_size` this branch
            // is only taken if an offset is zero in both axes, which none are;
            // kept as a guard for completeness.
            if door < MAX_MAP_FOLLOW {
                let nx = xpos + DOOR_OFFSETS[door][0];
                let ny = ypos + DOOR_OFFSETS[door][1];
                if nx >= 0 && nx <= ns_size && ny >= 0 && ny <= ew_size {
                    let mark = VDOOR_MARKS[door % 4];
                    let tx = x + DOOR_OFFSETS[door][0];
                    let ty = y + DOOR_OFFSETS[door][1];
                    if (0..MAX_MAP).contains(&tx) && (0..MAX_MAP).contains(&ty) {
                        self.grid[tx as usize][ty as usize] = mark;
                        let ox = x + OFFSETS[door][0];
                        let oy = y + OFFSETS[door][1];
                        if (0..MAX_MAP).contains(&ox)
                            && (0..MAX_MAP).contains(&oy)
                            && self.grid[ox as usize][oy as usize] == SECT_EMPTY
                        {
                            self.map_area(world, room, ox, oy, min, max, nx, ny, ns_size, ew_size);
                        }
                    }
                    continue;
                }
            }
            let Some(prospect) = map_exit(world, room, door) else {
                continue;
            };
            // Directional consistency (with ns/ew size zero all pass, as in
            // the source where those locals are never assigned).
            let x_ok = match door {
                0 | 6 | 7 => xpos <= 0,
                2 | 8 | 9 => xpos >= ns_size,
                _ => true,
            };
            let y_ok = match door {
                3 | 6 | 9 => ypos <= 0,
                1 | 7 | 8 => ypos >= ew_size,
                _ => true,
            };
            let aligned_x = match door {
                0 | 2 => ypos == 0,
                6..=9 => ypos == 0,
                _ => xpos == 0,
            };
            let aligned_y = match door {
                1 | 3 => xpos == 0,
                6..=9 => xpos == 0,
                _ => true,
            };
            if !x_ok || !y_ok || !aligned_x || !aligned_y {
                continue;
            }
            if reverse_goes_elsewhere(world, prospect, REV_DIR[door], room) {
                if (0..MAX_MAP).contains(&x) && (0..MAX_MAP).contains(&y) {
                    self.grid[x as usize][y as usize] = SECT_STRANGE;
                }
                return;
            }
            if !self.worldmap {
                let dx = x + DOOR_OFFSETS[door][0];
                let dy = y + DOOR_OFFSETS[door][1];
                if (0..MAX_MAP).contains(&dx) && (0..MAX_MAP).contains(&dy) {
                    let cell = &mut self.grid[dx as usize][dy as usize];
                    if *cell == DOOR_NONE || *cell == SECT_EMPTY {
                        *cell = DOOR_MARKS[door];
                    } else if ((door == 7) && *cell == DOOR_UP)
                        || ((door == 4) && *cell == DOOR_DIAGNE)
                    {
                        *cell = DOOR_UP_AND_NE;
                    } else if ((door == 8) && *cell == DOOR_DOWN)
                        || ((door == 5) && *cell == DOOR_DIAGNW)
                    {
                        *cell = DOOR_DOWN_AND_SE;
                    }
                }
            }
            let (px, py) = match door {
                0 => (
                    ns_size,
                    if reverse_exists(world, prospect, 2) {
                        ypos
                    } else {
                        ew_size / 2
                    },
                ),
                2 => (
                    0,
                    if reverse_exists(world, prospect, 0) {
                        ypos
                    } else {
                        ew_size / 2
                    },
                ),
                3 => (
                    if reverse_exists(world, prospect, 1) {
                        xpos
                    } else {
                        ns_size / 2
                    },
                    ew_size,
                ),
                1 => (
                    if reverse_exists(world, prospect, 3) {
                        xpos
                    } else {
                        ns_size / 2
                    },
                    0,
                ),
                6..=9 => (
                    if reverse_exists(world, prospect, REV_DIR[door]) {
                        xpos
                    } else {
                        ns_size / 2
                    },
                    if reverse_exists(world, prospect, REV_DIR[door]) {
                        ypos
                    } else {
                        ew_size / 2
                    },
                ),
                _ => (xpos, ypos),
            };
            let offsets = if self.worldmap {
                &OFFSETS_WORLDMAP
            } else {
                &OFFSETS
            };
            let ox = x + offsets[door][0];
            let oy = y + offsets[door][1];
            if (0..MAX_MAP).contains(&ox)
                && (0..MAX_MAP).contains(&oy)
                && self.grid[ox as usize][oy as usize] == SECT_EMPTY
            {
                self.map_area(world, prospect, ox, oy, min, max, px, py, ns_size, ew_size);
            }
        }
    }

    fn string_map(&self, centre: i32, size: i32) -> Vec<String> {
        let mut rows = Vec::new();
        for x in (centre - CANVAS_HEIGHT / 2)..=(centre + CANVAS_HEIGHT / 2) {
            let mut row = String::new();
            for y in (centre - CANVAS_WIDTH / 6)..=(centre + CANVAS_WIDTH / 6) {
                if (centre - x).abs() <= size && (centre - y).abs() <= size {
                    row.push_str(map_symbol(self.grid[x as usize][y as usize]));
                } else {
                    row.push_str(map_symbol(SECT_EMPTY));
                }
            }
            rows.push(row.trim_end().to_owned());
        }
        rows
    }

    fn world_map(&self, centre: i32, size: i32, rectangle: bool) -> Vec<String> {
        let mut rows = Vec::new();
        for x in (centre - CANVAS_HEIGHT / 2)..=(centre + CANVAS_HEIGHT / 2) {
            let mut row = String::new();
            for y in (centre - CANVAS_WIDTH / 2)..=(centre + CANVAS_WIDTH / 2) {
                let inside = if rectangle {
                    (centre - y).abs() <= size * 2 && (centre - x).abs() <= size
                } else {
                    let dx = centre - x;
                    let dy = centre - y;
                    dx * dx + (dy * dy) / 4 <= size * size + 1
                };
                if inside {
                    row.push_str(world_symbol(self.grid[x as usize][y as usize]));
                } else {
                    row.push(' ');
                }
            }
            rows.push(row.trim_end().to_owned());
        }
        rows
    }
}

fn reverse_exists(world: &World, room: Entity, dir: usize) -> bool {
    exit_key(dir).is_some_and(|key| {
        world
            .get::<Exits>(room)
            .is_some_and(|exits| exits.map.contains_key(&key))
    })
}

fn atoi(text: &str) -> i32 {
    let text = text.trim_start();
    let digits: String = text
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().unwrap_or(0)
}

/// `do_map`: draw the character's surroundings and return whether the command
/// was handled (always true for a player).
pub fn do_map(world: &mut World, ch: Entity, arg: &str) -> bool {
    let Some(room) = world.get::<Location>(ch).map(|location| location.room) else {
        return false;
    };
    if room_is_dark(world, room) && !has_light(world, ch) {
        send_to_char(world, ch, "It is too dark to see the map.");
        return true;
    }
    if is_blind(world, ch) {
        send_to_char(world, ch, "You can't see the map while blind!");
        return true;
    }
    let mut worldmap = zone_is_worldmap(world, room);
    let mut args = arg.split_whitespace();
    let first = args.next().unwrap_or("");
    let second = args.next().unwrap_or("");
    let mut size = if first.is_empty() { 6 } else { atoi(first) };
    if !second.is_empty() {
        let lower = second.to_lowercase();
        if "normal".starts_with(&lower) {
            worldmap = false;
        } else if "world".starts_with(&lower) {
            worldmap = true;
        } else {
            send_to_char(world, ch, "Usage: map <distance> [ normal | world ]");
            return true;
        }
    }
    let rectangle = size < 0;
    if size < 0 {
        size = -size;
    }
    let size = size.clamp(1, MAX_MAP_SIZE);
    let centre = MAX_MAP / 2;
    let min = if worldmap {
        centre - 2 * size
    } else {
        centre - size
    };
    let max = if worldmap {
        centre + 2 * size
    } else {
        centre + size
    };
    let mut canvas = Canvas::new(room, worldmap);
    canvas.map_area(world, room, centre, centre, min, max, 0, 0, 0, 0);
    canvas.grid[centre as usize][centre as usize] = SECT_HERE;
    send_to_char(world, ch, " -tbaMUD Map System-");
    send_to_char(world, ch, "  .-.__--.,--.__.-.");
    let rows = if worldmap {
        canvas.world_map(centre, size, rectangle)
    } else {
        canvas.string_map(centre, size)
    };
    for row in rows {
        send_to_char(world, ch, &row);
    }
    send_to_char(world, ch, " `.-.__--.,-.__.-.-'");
    if worldmap {
        send_to_char(
            world,
            ch,
            "! You  . Inside  C City  , Field  Y Forest  m Hills  M Mountain  ~ Swim  = Boat  ^ Flying  U Underwater  ? Strange",
        );
    } else {
        send_to_char(
            world,
            ch,
            "[!] You  [.] Inside  [C] City  [,] Field  [Y] Forest  [m] Hills  [M] Mountain  [~] Swim  [=] Boat  [^] Flying  [U] Underwater",
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use mib_protocol::prelude::ExitKey;

    #[test]
    fn symbols_match_the_c_table() {
        assert_eq!(map_symbol(SECT_HERE), "[!]");
        assert_eq!(map_symbol(SECT_STRANGE), "[?]");
        assert_eq!(map_symbol(1), "[C]");
        assert_eq!(world_symbol(SECT_HERE), "!");
        assert_eq!(map_symbol(DOOR_NS), " | ");
        assert_eq!(map_symbol(DOOR_NONE), "   ");
    }

    #[test]
    fn atoi_is_lenient_like_the_c() {
        assert_eq!(atoi("12"), 12);
        assert_eq!(atoi("-3"), -3);
        assert_eq!(atoi("7world"), 7);
        assert_eq!(atoi("abc"), 0);
    }

    #[test]
    fn exit_key_is_independent_of_room() {
        assert_eq!(exit_key(0), Some(ExitKey::North));
        assert_eq!(exit_key(9), Some(ExitKey::Southwest));
    }
}
