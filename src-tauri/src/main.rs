#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// exe の名前を TStreamerFinder にしているため
#![allow(non_snake_case)]
fn main() {
    tstreamerfinder_lib::run()
}
