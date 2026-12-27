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
//!
//! ## Structured frontends and coordinates
//!
//! A session whose engine `Connection` advertises
//! [`FrontendCapabilities::gmcp_like`](mib_protocol::prelude::FrontendCapabilities)
//! (telnet with GMCP negotiated, or a structured WebSocket client) also gets
//! the same canvas as a `Map.Info` `GmcpLike` frame: room-relative
//! coordinates, sector metadata and the visible exits between mapped rooms.
//! Text clients keep the ASCII map alone.
//!
//! At module install [`assign_room_coords`] derives a deterministic global
//! layout from the exit graph and writes it to each TBA `Room::coord`. The
//! source world has no coordinates; this gives `Room.Info.coord`,
//! `Scene.coord` and frontend map panels a real 2D/3D layout without changing
//! the converted content.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde::Serialize;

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

/// GMCP namespace of the structured map frame (`map` command).
pub const MAP_NAMESPACE: &str = "Map.Info";

/// Global layout deltas for the runtime `Room.coord` derivation, indexed like
/// [`OFFSETS`] (north, east, south, west, up, down, NW, NE, SE, SW). `x` is
/// east, `y` north, `z` up, matching MIB's `Coord`.
const LAYOUT_DELTAS: [(i32, i32, i32); 10] = [
    (0, 1, 0),
    (1, 0, 0),
    (0, -1, 0),
    (-1, 0, 0),
    (0, 0, 1),
    (0, 0, -1),
    (-1, 1, 0),
    (1, 1, 0),
    (1, -1, 0),
    (-1, -1, 0),
];

/// Width of the packed area grid for global room coordinates.
const AREA_PACK_WIDTH: i32 = 256;
/// Blank columns left between packed area layouts.
const AREA_PACK_GAP: i32 = 4;

/// The structured map sent as a `Map.Info` GMCP frame to capable sessions.
///
/// Coordinates are relative to the current room `(0, 0)` with `x` east and
/// `y` north, in room steps. `step` is the map grid's step (`2` for the
/// normal map, `1` for a world map). One-way exits that make the C map show
/// `[?]` mark the room `strange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapView {
    pub current: String,
    pub num: u32,
    pub name: String,
    pub area: String,
    pub sector: String,
    pub size: i32,
    pub worldmap: bool,
    pub rectangular: bool,
    pub step: i32,
    pub rooms: Vec<MapRoomView>,
    pub links: Vec<MapLinkView>,
}

/// One room cell of [`MapView`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapRoomView {
    pub key: String,
    pub num: u32,
    pub name: String,
    pub area: String,
    pub sector: String,
    pub x: i32,
    pub y: i32,
    pub current: bool,
    pub strange: bool,
}

/// One passable exit between two rooms shown in [`MapView::rooms`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapLinkView {
    pub from: String,
    pub to: String,
    pub direction: String,
    pub one_way: bool,
}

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

fn sector_name(sector: Sector) -> &'static str {
    match sector {
        Sector::Inside => "inside",
        Sector::City => "city",
        Sector::Field => "field",
        Sector::Forest => "forest",
        Sector::Hills => "hills",
        Sector::Mountain => "mountain",
        Sector::WaterSwim => "water_swim",
        Sector::WaterNoSwim => "water_no_swim",
        Sector::Flying => "flying",
        Sector::Underwater => "underwater",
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
    /// Which room each grid cell was filled from (doors, empty cells and
    /// overwritten strange cells stay `None` only when no room got there).
    room_at: [[Option<Entity>; 51]; 51],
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
            room_at: [[None; 51]; 51],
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
        self.room_at[x as usize][y as usize] = Some(room);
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

/// Build the structured projection of a mapped [`Canvas`].
fn build_view(
    world: &World,
    canvas: &Canvas,
    current: Entity,
    size: i32,
    worldmap: bool,
    rectangle: bool,
) -> MapView {
    let centre = MAX_MAP / 2;
    let step = if worldmap { 1 } else { 2 };
    let (current_key, current_num, current_name, current_area, current_sector) =
        match world.get::<Room>(current) {
            Some(room) => (
                room.key.to_string(),
                room.num,
                room.name.clone(),
                room.area.to_string(),
                sector_name(room.sector).to_owned(),
            ),
            None => (
                String::new(),
                0,
                String::new(),
                String::new(),
                "inside".to_owned(),
            ),
        };
    let row_min = centre - CANVAS_HEIGHT / 2;
    let row_max = centre + CANVAS_HEIGHT / 2;
    let col_min = if worldmap {
        centre - CANVAS_WIDTH / 2
    } else {
        centre - CANVAS_WIDTH / 6
    };
    let col_max = if worldmap {
        centre + CANVAS_WIDTH / 2
    } else {
        centre + CANVAS_WIDTH / 6
    };
    let mut rooms = Vec::new();
    let mut ordered: Vec<Entity> = Vec::new();
    let mut seen: HashSet<Entity> = HashSet::new();
    for grid_x in row_min..=row_max {
        for grid_y in col_min..=col_max {
            let inside = if worldmap {
                if rectangle {
                    (centre - grid_y).abs() <= size * 2 && (centre - grid_x).abs() <= size
                } else {
                    let dx = centre - grid_x;
                    let dy = centre - grid_y;
                    dx * dx + (dy * dy) / 4 <= size * size + 1
                }
            } else {
                (centre - grid_x).abs() <= size && (centre - grid_y).abs() <= size
            };
            if !inside {
                continue;
            }
            let Some(room) = canvas.room_at[grid_x as usize][grid_y as usize] else {
                continue;
            };
            if !seen.insert(room) {
                continue;
            }
            let Some(data) = world.get::<Room>(room) else {
                continue;
            };
            let code = canvas.grid[grid_x as usize][grid_y as usize];
            rooms.push(MapRoomView {
                key: data.key.to_string(),
                num: data.num,
                name: data.name.clone(),
                area: data.area.to_string(),
                sector: sector_name(data.sector).to_owned(),
                x: (grid_y - centre) / step,
                y: -(grid_x - centre) / step,
                current: room == current,
                strange: code == SECT_STRANGE,
            });
            ordered.push(room);
        }
    }
    let mapped: HashSet<Entity> = ordered.iter().copied().collect();
    let mut links = Vec::new();
    for room in ordered {
        let Some(data) = world.get::<Room>(room) else {
            continue;
        };
        for (door, &reverse) in REV_DIR.iter().enumerate() {
            let Some(dest) = map_exit(world, room, door) else {
                continue;
            };
            if !mapped.contains(&dest) {
                continue;
            }
            let Some(direction) = exit_key(door) else {
                continue;
            };
            let Some(target) = world.get::<Room>(dest) else {
                continue;
            };
            links.push(MapLinkView {
                from: data.key.to_string(),
                to: target.key.to_string(),
                direction: direction.as_str().to_owned(),
                one_way: reverse_goes_elsewhere(world, dest, reverse, room),
            });
        }
    }
    links.sort_by(|left, right| {
        (&left.from, &left.direction, &left.to).cmp(&(&right.from, &right.direction, &right.to))
    });
    MapView {
        current: current_key,
        num: current_num,
        name: current_name,
        area: current_area,
        sector: current_sector,
        size,
        worldmap,
        rectangular: rectangle,
        step,
        rooms,
        links,
    }
}

/// Queue a `Map.Info` frame for a GMCP-capable session.
fn send_map_frame(world: &mut World, ch: Entity, view: &MapView) {
    if let Some(mut output) = world.get_resource_mut::<Messages<OutputEvent>>() {
        output.write(OutputEvent {
            session: ch,
            payload: OutboundPayload::GmcpLike {
                namespace: MAP_NAMESPACE.to_owned(),
                body: serde_json::to_value(view).unwrap_or_default(),
            },
        });
    }
}

/// A room in the runtime layout pass.
struct LayoutRoom {
    entity: Entity,
    num: u32,
    start: bool,
    exits: [Option<String>; MAX_MAP_DIR],
}

/// One raw room row collected before the exit targets are keyed.
struct LayoutRow {
    entity: Entity,
    key: String,
    num: u32,
    start: bool,
    targets: Vec<Option<Entity>>,
}

/// Derive deterministic global map coordinates for every TBA room
/// (`tba.<vnum>`) from its exits and write them to `Room::coord`.
///
/// The tbaMUD source has no map coordinates. The engine falls back to
/// `(vnum, 0, 0)`, which puts every room in one horizontal line. This pass
/// lays each area out by BFS over its incoming/outgoing exits (start room
/// first, then the lowest vnum, then a free seed for disconnected rooms),
/// packs area bounding boxes into a grid, and leaves coords on `(x east, y
/// north, z up)`. It runs from [`TbaModule::install`](crate::module::TbaModule)
/// on boot and on hot reload, so `Room.Info.coord` and frontend map panels
/// receive a usable layout.
pub fn assign_room_coords(world: &mut World) {
    let content_zones: Vec<(u32, u32, u32)> = world
        .get_resource::<TbaContent>()
        .map(|content| {
            content
                .zones
                .iter()
                .map(|(number, zone)| (*number, zone.bot, zone.top))
                .collect()
        })
        .unwrap_or_default();
    let rows: Vec<LayoutRow> = {
        let mut query = world.query::<(Entity, &Room, Option<&Exits>)>();
        query
            .iter(world)
            .filter_map(|(entity, room, exits)| {
                let key = room.key.to_string();
                if !key.starts_with("tba.") {
                    return None;
                }
                let targets = (0..MAX_MAP_DIR)
                    .map(|door| {
                        let key = exit_key(door)?;
                        exits.and_then(|exits| exits.map.get(&key).copied())
                    })
                    .collect();
                Some(LayoutRow {
                    entity,
                    key,
                    num: room.num,
                    start: room.tags.contains(&RoomTag::StartRoom),
                    targets,
                })
            })
            .collect()
    };
    let entity_key: HashMap<Entity, String> = rows
        .iter()
        .map(|row| (row.entity, row.key.clone()))
        .collect();
    let mut rooms: BTreeMap<String, LayoutRoom> = BTreeMap::new();
    for row in rows {
        let mut exits: [Option<String>; MAX_MAP_DIR] = Default::default();
        for (door, target) in row.targets.into_iter().enumerate() {
            exits[door] = target.and_then(|target| entity_key.get(&target).cloned());
        }
        rooms.insert(
            row.key,
            LayoutRoom {
                entity: row.entity,
                num: row.num,
                start: row.start,
                exits,
            },
        );
    }
    let mut groups: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for (key, room) in &rooms {
        let zone = content_zones
            .iter()
            .find(|(_, bot, top)| room.num >= *bot && room.num <= *top)
            .map_or(room.num / 100, |(number, _, _)| *number);
        groups.entry(zone).or_default().push(key.clone());
    }
    for ids in groups.values_mut() {
        ids.sort_by(|left, right| {
            let left_room = rooms.get(left);
            let right_room = rooms.get(right);
            let left_key = (
                !left_room.is_some_and(|room| room.start),
                left_room.map_or(u32::MAX, |room| room.num),
                left,
            );
            let right_key = (
                !right_room.is_some_and(|room| room.start),
                right_room.map_or(u32::MAX, |room| room.num),
                right,
            );
            left_key.cmp(&right_key)
        });
    }
    let mut cursor_x = 0;
    let mut cursor_y = 0;
    let mut row_height = 0;
    let mut global: BTreeMap<String, (i32, i32, i32)> = BTreeMap::new();
    for ids in groups.values() {
        let local = layout_group(ids, &rooms);
        if local.is_empty() {
            continue;
        }
        let min_x = local.values().map(|coord| coord.0).min().unwrap_or(0);
        let max_x = local.values().map(|coord| coord.0).max().unwrap_or(0);
        let min_y = local.values().map(|coord| coord.1).min().unwrap_or(0);
        let max_y = local.values().map(|coord| coord.1).max().unwrap_or(0);
        let width = max_x - min_x + 1;
        let height = max_y - min_y + 1;
        if cursor_x > 0 && cursor_x + width > AREA_PACK_WIDTH {
            cursor_x = 0;
            cursor_y += row_height + AREA_PACK_GAP;
            row_height = 0;
        }
        let offset_x = cursor_x - min_x;
        let offset_y = cursor_y - min_y;
        for (key, (x, y, z)) in local {
            global.insert(key, (x + offset_x, y + offset_y, z));
        }
        cursor_x += width + AREA_PACK_GAP;
        row_height = row_height.max(height);
    }
    for (key, (x, y, z)) in global {
        if let Some(room) = rooms.get(&key)
            && let Some(mut data) = world.get_mut::<Room>(room.entity)
        {
            data.coord = (x, y, z);
        }
    }
}

/// BFS layout for one area: deterministic, collision-tolerant.
fn layout_group(
    ids: &[String],
    rooms: &BTreeMap<String, LayoutRoom>,
) -> BTreeMap<String, (i32, i32, i32)> {
    let mut remaining: BTreeSet<String> = ids.iter().cloned().collect();
    let mut assigned: BTreeMap<String, (i32, i32, i32)> = BTreeMap::new();
    let mut occupied: BTreeSet<(i32, i32, i32)> = BTreeSet::new();
    while let Some(root) = remaining.iter().next().cloned() {
        let seed = if assigned.is_empty() {
            (0, 0, 0)
        } else {
            let mut step: i64 = 0;
            loop {
                let x = (step % 64) as i32;
                let y = -(step / 64) as i32;
                let candidate = (x, y, 0);
                if !occupied.contains(&candidate) {
                    break candidate;
                }
                step += 1;
            }
        };
        occupied.insert(seed);
        assigned.insert(root.clone(), seed);
        remaining.remove(&root);
        let mut queue = VecDeque::from([root]);
        while let Some(current) = queue.pop_front() {
            let Some(coord) = assigned.get(&current).copied() else {
                continue;
            };
            let Some(room) = rooms.get(&current) else {
                continue;
            };
            for (door, target) in room.exits.iter().enumerate() {
                let Some(target) = target else {
                    continue;
                };
                if !remaining.contains(target) {
                    continue;
                }
                let delta = LAYOUT_DELTAS[door];
                let candidate = (coord.0 + delta.0, coord.1 + delta.1, coord.2 + delta.2);
                if occupied.contains(&candidate) {
                    continue;
                }
                occupied.insert(candidate);
                assigned.insert(target.clone(), candidate);
                remaining.remove(target);
                queue.push_back(target.clone());
            }
        }
    }
    assigned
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
    canvas.room_at[centre as usize][centre as usize] = Some(room);
    let structured = world
        .get::<Connection>(ch)
        .is_some_and(|connection| connection.capabilities.gmcp_like);
    let view = structured.then(|| build_view(world, &canvas, room, size, worldmap, rectangle));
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
    if let Some(view) = view {
        send_map_frame(world, ch, &view);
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
