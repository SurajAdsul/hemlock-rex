//! Agent panes: which one receives a send or an ask (decision 9), and the
//! `hl agents`, `hl ask` and `hl send` commands.

#[expect(
    dead_code,
    reason = "agent routing, in the commits that follow, starts and finds CLIs"
)]
pub mod clis;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "gather and the commands, next, use it")
)]
pub mod rank;
