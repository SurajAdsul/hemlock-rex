//! The viewer app every viewer command runs in (architecture shape B).

pub mod app;
pub mod control;
pub mod input;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the Detail screen (phase 3) renders bodies with it"
    )
)]
pub mod markdown;
