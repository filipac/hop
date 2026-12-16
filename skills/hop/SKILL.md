---
name: hop
description: Serve a git worktree on its Laravel Herd site (and any tunnel in front of it) with the `hop` CLI, set worktrees up to run, give one its own copy of the database, and create or remove worktrees. Use after you create or enter a worktree (GitButler `but worktree new`, or one the harness made) in a repo hop knows, to offer serving it in the browser; before you remove such a worktree; when a task needs the user to test a branch in the browser; and when the user mentions hop, a .test site, the tunnel, which worktree a site serves, or a worktree's database.
---

# hop: serve worktrees through Herd

A Herd site (`shop.test`, and a Cloudflare tunnel in front of it) serves one folder: a symlink in Herd's `Sites/`. `hop` re-points that link at any worktree of the site's repo and reloads PHP-FPM, so the next request comes from that worktree. It also sets worktrees up, copies the main database for one, and makes and removes worktrees.

## Ground rules

- **Never run bare `hop`.** That opens the interactive TUI. Use the subcommands below.
- **A site serves one worktree at a time, for everyone**: the browser, the tunnel, other agents testing. Switching is the user's call. Offer it, and switch only when they agree or asked for it. Say what it served before, so they can switch back (`hop <site> main`).
- `hop rm`, `hop doctor` and `hop add` ask before they act. Pass `-y` only after the user has agreed to that exact action.
- hop works outside the workspace: Herd's config, PHP-FPM signals, MySQL. In a sandbox, ask for the permission to run it, or ask the user to run the command.
- Don't edit `~/.config/hop/config.toml` without asking (`hop config` prints its path).

## Start with `hop info`

Run `hop info` inside the worktree (or `hop info <dir>`). It prints `key: value` lines: `site`, `host`, `url`, `tree`, `branch`, `served` (yes, or what the site serves now), `missing` (`.env`, `vendor`, `node_modules`, `built assets`, or `nothing`), and `database`. Exit status 1 means the repo is not a hop site; offer `hop add` (it shows the entry and asks before writing it).

## With GitButler worktrees

1. **After you create or enter a worktree** (`but worktree new <branch>`, see the gitbutler skill), run `hop info`. If it is a hop site:
   - If `missing` is not `nothing`, set it up:
     - `hop setup` runs the site's recipe: copy config, clone `vendor`/`node_modules` from main, install, build.
     - For a site with no recipe, `hop untracked` copies every gitignored file of the main checkout (`vendor`, `node_modules`, `.env`, `storage`, built assets).
   - Then offer: "Serve `<tree>` on `<host>` (`<url>`)? It serves `<current>` now." On yes, run `hop .` from inside the worktree, or `hop <site> <tree>`. `hop . -s` sets the tree up first.
2. **Or let hop make the worktree.** `hop new <site> <branch>` runs the site's configured command (GitButler in a GitButler setup) and then sets the tree up. `hop clone <site> <branch>` copies the gitignored files instead of setting up.
   - Add `-i` for its own database, `--switch` to serve it right away (only with the user's OK), and `--from <base>` for another start.
   - An existing branch is checked out, a branch only on origin starts from `origin/<branch>`, and a branch checked out in another worktree is refused.
3. **Database.** By default a worktree shares the main tree's database.
   - When the work migrates, seeds, or writes data the user would not want in main, offer `hop isolate`. It copies the main database into `<db>__hop_<tree>` on the same server and points only this tree's config at it. `--refresh` copies main again.
   - `hop share` goes back to the main database and drops the copy.
4. **Removing a worktree of a hop site:** use `hop rm <site> <tree>` rather than `but worktree remove`.
   - It serves main first if the site serves this tree, removes the worktree with the site's configured command (GitButler), and drops the tree's own database.
   - The branch stays. `-D` deletes it too, and only with the user's OK: the question says whether the branch has commits that are not merged or pushed.
   - Uncommitted changes make it refuse. `--force` removes the worktree anyway and loses them, so ask first.
5. **Worktree removed some other way?** `hop doctor` lists databases whose worktree is gone and asks before dropping them. Without a terminal it only reports; drop them with `hop doctor -y` once the user agrees.

## Commands

| Command | Does |
|---|---|
| `hop info [dir]` | Site, tree, served or not, what it lacks, its database |
| `hop ls` / `hop <site>` | Every site, or one: what it serves, each worktree's state |
| `hop .` / `hop <site> <tree>` | Serve the current worktree / that one (`main`, part of the folder or branch name, or a path). `-s` sets up first, `-i` isolates the database first |
| `hop new <site> <branch>` | New worktree, then setup (`--no-setup`, `-i`, `--switch`, `--from`) |
| `hop clone <site> <branch>` | New worktree, then a copy of every gitignored file of main (`--all`: other untracked files too) |
| `hop setup` / `env` / `deps` / `build` `[site] [tree]` | Full setup / copy config / clone + install dependencies / build assets |
| `hop untracked [site] [tree]` | Copy every gitignored file of main into an existing worktree |
| `hop isolate` / `hop share` `[site] [tree]` | Own database copy / back to the main one (`--refresh`, `--keep`) |
| `hop rm <site> <tree>` | Remove the worktree (`-D` branch too, `--force`, `--keep-db`, `-y`) |
| `hop db [site]`, `hop doctor [site]` | Database per worktree; health check and orphaned databases |
| `hop path <site>`, `hop open <site>`, `hop shell`, `hop fork` | Served folder, open the url, a shell in the tree, open it in the git client |

Without a tree, the helpers use the worktree you are in, else the one the site serves.

## Tell the user

- After a switch, give the url from `hop info` (often a tunnel), and what it served before.
- After `build`, `deps` or `setup`, hop lists the files the command changed in the worktree (rebuilt committed assets, say). Do not commit them unless the task meant to, and mention them.

## When something is off

- **The old tree still answers:** `hop path <site>` shows the folder the site serves. hop reloads PHP-FPM after each switch; `hop doctor` checks that it found Herd's PHP-FPM.
- **"Unknown database" after `isolate`:** the app connects to a different MySQL port than hop guessed. `hop doctor` warns about this when several servers run; the fix is `default_port` in the site's `[site.db]`.
- **A worktree is missing from the list:** git no longer knows it, or its folder is gone. `hop doctor` reports stale entries (`git worktree prune` clears them).
