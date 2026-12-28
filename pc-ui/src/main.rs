//! `ultimate-engine-pc-ui [project | script.ues | ws://host:port#key]`

fn main() -> eframe::Result {
    ultimate_engine_pc_ui::run(std::env::args_os().nth(1).map(Into::into))
}
