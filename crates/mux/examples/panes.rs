//! Fills a running null-term with panes for `bench/panes.py` (T5). Finds the mux through
//! `NULL_TERM_SOCKET`: `panes tabs 10` or `panes splits 16`

use ipc::Client;
use mux_protocol::{ClientRole, GridSize, PaneId, Request, Response, SpawnTarget, SplitDir};

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [kind, count] = &args[..] else {
        panic!("expected a kind and a count");
    };
    let count: usize = count.parse().unwrap();
    let socket = std::env::var_os(ipc::SOCKET_ENV).expect("no mux socket");
    let client = Client::connect(socket.as_ref(), ClientRole::Cli, |_| {}).unwrap();
    let Response::State { tabs, panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected state");
    };
    let mut panes: Vec<_> = panes.iter().map(|pane| pane.id).collect();
    match kind.as_str() {
        "tabs" => {
            let window = tabs.first().map(|tab| tab.window);
            while panes.len() < count {
                panes.push(spawn(&client, SpawnTarget::NewTab { window }));
            }
        }
        "splits" => {
            // Halves every pane in turn, which ends in an even grid.
            let mut dir = SplitDir::Right;
            while panes.len() < count {
                for pane in panes.clone().into_iter().take(count - panes.len()) {
                    let ratio = 0.5;
                    panes.push(spawn(&client, SpawnTarget::Split { pane, dir, ratio }));
                }
                dir = match dir {
                    SplitDir::Right => SplitDir::Down,
                    SplitDir::Down => SplitDir::Right,
                };
            }
        }
        _ => panic!("unknown kind: {kind}"),
    }
}

fn spawn(client: &Client, target: SpawnTarget) -> PaneId {
    let request = Request::SpawnPane {
        target,
        cmd: None,
        cwd: None,
        cwd_from: None,
        host: None,
        env: vec![],
        size: GridSize {
            cols: 80,
            rows: 24,
            cell_px: (8, 16),
        },
    };
    match client.call(request).unwrap() {
        Response::Pane(id) => id,
        other => panic!("{other:?}"),
    }
}
