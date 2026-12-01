//! `cryopod adopt [--dry-run] [--include-unverified]`.

use std::io;

use crate::adopt::{Adopter, Run, Verify};

pub(super) fn adopt(args: &[String]) -> i32 {
    let (mut run, mut verify) = (Run::Apply, Verify::Strict);
    for a in args {
        match a.as_str() {
            "--dry-run" => run = Run::DryRun,
            "--include-unverified" => verify = Verify::IncludeUnverified,
            _ => {
                eprintln!("usage: cryopod adopt [--dry-run] [--include-unverified]");
                return 2;
            }
        }
    }
    let adopter = Adopter::real();
    let cs = match adopter.find(&mut io::stderr()) {
        Ok(cs) => cs,
        Err(e) => {
            eprintln!("cryopod: {e}");
            return 1;
        }
    };
    adopter.report(&cs, run, verify, &mut io::stdout())
}
