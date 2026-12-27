# vltracker

A lightweight VALORANT match tracker and overlay for Windows. One small `.exe`, no ads, no account, nothing running inside the game.

> **Early beta.** Expect rough edges, and please [report problems](https://github.com/yshiproto/vl-tracker/issues).

## What it does

- **Agent select:** your team's ranks and impact ratings under their cards, and your best agents on the map.
- **Loading screen:** rank, impact, K/D and headshot rate for both teams.
- **During the match:** press F8 for a scoreboard with everyone's recent stats. Hidden the rest of the time.
- **After the match:** a report with your rank rating change, how you did against your average, and both teams.
- **Between matches:** match history and your record per agent and map.
- **Who is queued together**, inferred from recent matches.

Players who hide their name in VALORANT stay hidden here, and are never looked up.

## Install

You need 64-bit Windows 10 or 11.

1. Download the `.zip` from the [latest release](https://github.com/yshiproto/vl-tracker/releases) and extract it anywhere.
2. Run `vltracker.exe`. Windows may warn that it is from an unknown publisher, because the app isn't code-signed. If you downloaded it from this page, choose **More info**, then **Run anyway**.
3. Create a free key in the [HenrikDev dashboard](https://api.henrikdev.xyz/dashboard/api-keys), paste it into **HenrikDev key** and press **Save**. Ranks work without it; history, stats and impact don't.
4. Start VALORANT. Matches are detected automatically.

To uninstall, delete the folder, plus `%APPDATA%\vltracker` and `%LOCALAPPDATA%\vltracker`.

## Using the overlay

| Key | Action |
|---|---|
| F8 | Make the overlay clickable, or show and hide it during a match |
| Shift+F8 | Drag the boxes into place if they don't line up with the player cards |

Both keys can be changed in `%APPDATA%\vltracker\config.json`.

**Overlay not showing in Fullscreen?** It works while Windows' fullscreen optimizations are on, which is the default. If they are off, right-click `VALORANT-Win64-Shipping.exe`, open **Properties › Compatibility**, and untick **Disable fullscreen optimizations**, or play in Windowed Fullscreen.

## Is it allowed?

**Use it at your own risk.** vltracker is not approved by or registered with Riot Games.

- It doesn't inject into the game, read its memory, or automate input. The overlay is an ordinary window on top.
- It reads your lobby from the Riot Client running on your PC, using your own login. That interface is unofficial and can change or stop working at any time.
- Riot's [developer policy](https://developer.riotgames.com/docs/valorant) says it won't approve apps that show opponents' stats before a match starts, or that show stats for players who haven't opted in. This app does both.

## Privacy

There is no vltracker server and no telemetry. The app talks to:

- the Riot Client on your PC, and Riot's servers with your login
- HenrikDev, which receives your API key and the IDs of the players being looked up
- valorant-api.com, for agent, rank and map data

Your API key is saved unencrypted in `%APPDATA%\vltracker\config.json`. Your Riot login is never saved.

## Build from source

Install [Rust](https://rustup.rs), then:

```
git clone https://github.com/yshiproto/vl-tracker.git
cd vl-tracker
cargo run --release
```

## License

[GPL-3.0](LICENSE). Licenses of the libraries used are in `THIRD-PARTY.txt` in each release.

vltracker isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone officially involved in producing or managing Riot Games properties. Riot Games, and all associated properties are trademarks or registered trademarks of Riot Games, Inc.
