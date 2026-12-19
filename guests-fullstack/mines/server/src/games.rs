use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nakd::AppError;
use rusqlite::{Connection, params};

use crate::limits::WriteBuckets;
use crate::proto::{
    BEST_COUNT, CODE_RATE_LIMITED, CODE_REFUSED, ID_BYTES, MAX_CELLS, SIZES, Size, decode_id, decode_name,
    decode_new_game, validate_name,
};

const GAME_LIFETIME: Duration = Duration::from_secs(60 * 60);
const NEW_GAMES_PER_SECOND: u32 = 2;
const MAX_GAMES: usize = 100_000;
const DATABASE_FILE: &str = "best.sqlite";
const CODE_SERVER: u32 = 500;

pub(crate) struct Games {
    tables: Mutex<GameTables>,
    database: Mutex<Connection>,
}

impl Games {
    pub(crate) fn open(data_dir: &Path, seed: Option<u64>) -> Result<Games, String> {
        std::fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
        let database = Connection::open(data_dir.join(DATABASE_FILE)).map_err(|error| error.to_string())?;
        database
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS best (size INTEGER NOT NULL, name TEXT NOT NULL, time_ms INTEGER NOT NULL)",
            )
            .map_err(|error| error.to_string())?;
        let clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |since| since.as_nanos() as u64);
        let tables = GameTables {
            games: HashMap::new(),
            results: HashMap::new(),
            buckets: WriteBuckets::new(NEW_GAMES_PER_SECOND),
            random: seed.unwrap_or(clock),
            logs_layouts: seed.is_some(),
        };
        Ok(Games {
            tables: Mutex::new(tables),
            database: Mutex::new(database),
        })
    }

    pub(crate) fn start(&self, ip: IpAddr, body: &[u8], now: Instant) -> Result<Vec<u8>, AppError> {
        let (size, first) = decode_new_game(body)
            .map(|(size, cell)| (usize::from(size), usize::from(cell)))
            .filter(|&(size, cell)| SIZES.get(size).is_some_and(|size| cell < size.cell_count()))
            .ok_or(AppError::new(CODE_REFUSED))?;
        let mut tables = self.tables.lock().unwrap();
        if !tables.buckets.take(ip, now) {
            return Err(AppError::new(CODE_RATE_LIMITED));
        }
        tables.buckets.remove_idle(now);
        tables.games.retain(|_, game| is_alive(game.started, now));
        tables.results.retain(|_, result| is_alive(result.ended, now));
        if tables.games.len() + tables.results.len() >= MAX_GAMES {
            return Err(AppError::new(CODE_RATE_LIMITED));
        }
        let id = getrandom::u64().map_err(|error| {
            eprintln!("mines-server: no random id: {error}");
            AppError::new(CODE_SERVER)
        })?;
        let mines = tables.place_mines(SIZES[size], first);
        let cells: Vec<u16> = (0..SIZES[size].cell_count())
            .filter(|&cell| mines[cell])
            .map(|cell| cell as u16)
            .collect();
        if tables.logs_layouts {
            let list: Vec<String> = cells.iter().map(u16::to_string).collect();
            eprintln!("mines-server: mines {}", list.join(","));
        }
        tables.games.insert(id, Game { size, started: now });
        let mut reply = id.to_le_bytes().to_vec();
        reply.extend(cells.iter().flat_map(|cell| cell.to_le_bytes()));
        Ok(reply)
    }

    // The clock stops when the won game arrives, so the time to type a name does not count. The reply holds the time and
    // whether it enters the ten fastest, and only a time that enters waits for a name.
    pub(crate) fn finish(&self, body: &[u8], now: Instant) -> Result<Vec<u8>, AppError> {
        let id = decode_id(body)
            .filter(|_| body.len() == ID_BYTES)
            .ok_or(AppError::new(CODE_REFUSED))?;
        let game = (self.tables.lock().unwrap().games.remove(&id))
            .filter(|game| is_alive(game.started, now))
            .ok_or(AppError::new(CODE_REFUSED))?;
        let time_ms = now.duration_since(game.started).as_millis() as u32;
        let faster: i64 = (self.database.lock().unwrap())
            .query_row(
                "SELECT COUNT(*) FROM best WHERE size = ?1 AND time_ms <= ?2",
                params![game.size as i64, i64::from(time_ms)],
                |row| row.get(0),
            )
            .map_err(report_database_error)?;
        let enters = faster < BEST_COUNT as i64;
        if enters {
            let result = Finished {
                size: game.size,
                time_ms,
                ended: now,
            };
            self.tables.lock().unwrap().results.insert(id, result);
        }
        let mut reply = time_ms.to_le_bytes().to_vec();
        reply.push(u8::from(enters));
        Ok(reply)
    }

    // Keeps the ten fastest of the size, the earlier row first among equal times
    pub(crate) fn name(&self, body: &[u8], now: Instant) -> Result<(), AppError> {
        let (id, name) = decode_name(body)
            .and_then(|(id, text)| Some((id, validate_name(text)?)))
            .ok_or(AppError::new(CODE_REFUSED))?;
        let result = (self.tables.lock().unwrap().results.remove(&id))
            .filter(|result| is_alive(result.ended, now))
            .ok_or(AppError::new(CODE_REFUSED))?;
        let database = self.database.lock().unwrap();
        let size = result.size as i64;
        database
            .execute(
                "INSERT INTO best (size, name, time_ms) VALUES (?1, ?2, ?3)",
                params![size, name, i64::from(result.time_ms)],
            )
            .and_then(|_| {
                database.execute(
                    "DELETE FROM best WHERE size = ?1 AND rowid NOT IN \
                     (SELECT rowid FROM best WHERE size = ?1 ORDER BY time_ms, rowid LIMIT ?2)",
                    params![size, BEST_COUNT as i64],
                )
            })
            .map_err(report_database_error)?;
        Ok(())
    }

    // The ten fastest of a size, each the time in ms, the length of the name and the name
    pub(crate) fn read_best(&self, size: Option<usize>) -> Result<Vec<u8>, AppError> {
        let size = size
            .filter(|&size| size < SIZES.len())
            .ok_or(AppError::new(CODE_REFUSED))?;
        let database = self.database.lock().unwrap();
        let read = || -> rusqlite::Result<Vec<u8>> {
            let mut statement = database
                .prepare_cached("SELECT name, time_ms FROM best WHERE size = ?1 ORDER BY time_ms, rowid LIMIT ?2")?;
            let mut reply = Vec::new();
            let rows = statement.query_map(params![size as i64, BEST_COUNT as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (name, time_ms) = row?;
                reply.extend_from_slice(&(time_ms as u32).to_le_bytes());
                reply.push(name.len() as u8);
                reply.extend_from_slice(name.as_bytes());
            }
            Ok(reply)
        };
        read().map_err(report_database_error)
    }
}

// The games in play, the won games that wait for a name, and the new games each address may start
#[rustfmt::skip]
struct GameTables {
    games        : HashMap<u64, Game>,
    results      : HashMap<u64, Finished>,
    buckets      : WriteBuckets,
    random       : u64,
    logs_layouts : bool,
}

impl GameTables {
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.random;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn place_mines(&mut self, size: Size, first: usize) -> [bool; MAX_CELLS] {
        let (neighbours, count) = size.collect_neighbours(first);
        let mut free: Vec<usize> = (0..size.cell_count())
            .filter(|&cell| cell != first && !neighbours[..count].contains(&cell))
            .collect();
        let mut mines = [false; MAX_CELLS];
        for placed in 0..size.mines {
            let pick = placed + (self.next_random() % (free.len() - placed) as u64) as usize;
            free.swap(placed, pick);
            mines[free[placed]] = true;
        }
        mines
    }
}

struct Game {
    size: usize,
    started: Instant,
}

struct Finished {
    size: usize,
    time_ms: u32,
    ended: Instant,
}

fn is_alive(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) < GAME_LIFETIME
}

fn report_database_error(error: rusqlite::Error) -> AppError {
    eprintln!("mines-server: database: {error}");
    AppError::new(CODE_SERVER)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::proto::encode_new_game;

    // Catches a saved time that runs to the name past the win
    #[test]
    fn the_best_time_ends_at_the_win_and_leaves_out_the_time_to_type_the_name() {
        let dir = std::env::temp_dir().join(format!("mines-server-test-{}", std::process::id()));
        let games = Games::open(&dir, Some(7)).unwrap();
        let start = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let reply = games.start(ip, &encode_new_game(0, 40), start).unwrap();
        let id = &reply[..ID_BYTES];
        let reply = games.finish(id, start + Duration::from_secs(1)).unwrap();
        games
            .name(&[id, b"ada"].concat(), start + Duration::from_secs(5))
            .unwrap();
        let best = games.read_best(Some(0)).unwrap();
        drop(games);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(reply, [&1000u32.to_le_bytes()[..], &[1]].concat());
        assert_eq!(best, [&1000u32.to_le_bytes()[..], &[3], b"ada"].concat());
    }
}
