# hop

Serve any git worktree of a project through its [Laravel Herd](https://herd.laravel.com) site, and switch between them in about 0.1 seconds, without restarting Herd.

If your agents work in worktrees and you test in the browser through a fixed hostname (`shop.test`, or a Cloudflare tunnel in front of it), `hop` points that hostname at whichever worktree you want to try. It also sets worktrees up (config, dependencies, built assets), can give a worktree its own copy of the database, and makes new worktrees.

```
 hop  1 shop   2 blog
 shop.test → feature-checkout  agent/checkout-redesign
 https://shop-dev.example.com   ⚠ 1 database(s) of removed worktrees: X drops them
┌ worktrees ──────────────────────────────────────────────────────────────────────────────┐
│    tree               branch                    env vendor node built db    chg  commit      │
│    shop main          main                       ✓   ✓      ✓    ✓    main  –    2 hours     │
│› ● feature-checkout   agent/checkout-redesign    ✓   ✓      ✓    ✓    own   3    20 minutes  │
│    fix-invoices       agent/fix-invoices         ✗   ✗      ✗    ✗    –     –    1 day       │
└─────────────────────────────────────────────────────────────────────────────────────────┘
 ⏎ switch m main s setup e env d deps b build u untracked i own db I share db f fork t shell
 n new tree c clone tree a add site x remove o open O .test X drop orphans r refresh ⇥ site q quit
```

The TUI opens on the site and worktree of the folder you start it in. It works with the mouse too: the wheel scrolls, a double-click switches, and the tabs and every bottom-bar item are buttons.

## How it works

A linked Herd site is a symlink, `~/Library/Application Support/Herd/config/valet/Sites/<name>`, and Herd's router resolves it on every request. `hop` re-points that link atomically: it creates a new link and renames it over the old one.

The only thing in the way is PHP's realpath cache, which remembers where the link pointed for up to 120 seconds. To clear it, `hop` sends a graceful reload (`SIGUSR2`) to Herd's running PHP-FPM masters. It finds them through Herd's PID files and checks them against `ps`. The next request is served by the new tree. Nginx and Herd are never restarted.

## Install

```sh
cargo install --git https://github.com/filipac/hop
```

macOS only: it uses Herd's paths and APFS clones.

## Configure

Run `hop add` inside a repo Herd serves (or press `a` in the TUI). It looks at the repo and proposes an entry: the site name from an existing Herd link, the app folder, install and build commands from composer and the npm/pnpm/yarn/bun lockfile, and the database keys from `.env`. Running `hop` with no config at all starts the same flow.

The config lives in `~/.config/hop/config.toml` (or `$HOP_CONFIG`), one `[[site]]` per Herd site:

```toml
[[site]]
name    = "shop"                         # the Herd site: Sites/shop, shop.test
repo    = "~/Code/shop"                  # any checkout of the repo; worktrees are found with git
app     = ["."]                          # the folder Herd serves inside each worktree (first that exists)
url     = "https://shop-dev.example.com" # what `o` opens, e.g. your tunnel; default https://shop.test
aliases = ["s"]
copy    = [".env"]                       # gitignored files copied from the main tree
clone   = ["vendor", "node_modules"]     # APFS-cloned from the main tree when missing
install = ["composer install --no-interaction", "npm install --no-audit --no-fund --no-save"]
build   = ["npm run build"]
built   = "public/build/manifest.json"   # exists once the assets are built

[site.db]                                # optional: per-worktree databases (MySQL / MariaDB)
file = ".env"                            # where the app reads its database settings
name = "DB_DATABASE"                     # these five are the defaults (Laravel's keys)
host = "DB_HOST"
port = "DB_PORT"
user = "DB_USERNAME"
pass = "DB_PASSWORD"
default_port = 3306                      # when the file sets no port; set it if the app's code defaults to another
```

For a monorepo, list the app folder: `app = ["apps/web", "."]`. The first folder that exists in a worktree wins, so older branches with a different layout still work.

`npm install --no-save` installs from the lockfile without writing it back, so a different npm version does not leave a rewritten `package-lock.json` in the worktree.

These settings are optional, shown with their defaults:

```toml
herd_sites = "~/Library/Application Support/Herd/config/valet/Sites"
herd_pids  = "~/Library/Application Support/Herd/.pid"
reload_fpm = true
tld        = "test"
git_app    = "Fork"   # the app `f` / `hop fork` opens a worktree in (open -a <git_app>), e.g. "Tower"

[[site]]
# …
new       = "git worktree add --no-track -b {branch} {path} {base}"   # how `hop new` makes a worktree
remove    = "git worktree remove {force} {path}"   # how `hop rm` / x removes one ({force}: --force when you agreed to lose changes)
checkout  = "git worktree add {path} {branch}"     # `hop new` / `clone` for a branch that already exists
delete_branch = "git branch -D {branch}"           # x → b, `hop rm -D`
worktrees = "~/Code/shop-{slug}"   # where; default next to the repo, <repo folder>-{slug}
base      = "origin/main"          # what new branches start from; default origin's default branch
```

With GitButler, use `new = "but -C {repo} worktree new {branch} -A {base}"`, `checkout = "but -C {repo} worktree new {branch}"`, `remove = "but -C {repo} worktree remove {force} {path}"` and `delete_branch = "but -C {repo} branch delete {branch}"`.

`hop new` / `clone` take a branch name in three ways:

- A new name makes a new branch from the base.
- A local branch that no worktree has is checked out, so you can pick up a branch after removing its worktree.
- A branch that is only on origin (one an agent pushed, say) gets a local branch that starts there.

The TUI dialog says which one it will be as you type. A branch that another worktree has checked out is refused.

Removing a worktree keeps its branch. To delete the branch too, press `b` instead of `y` in the TUI, or pass `-D` to `hop rm`. The question says whether the branch has commits that are not in the base and not pushed, so you know if deleting it loses work. hop finds the new worktree by its branch, wherever the command put it.

## Use

```sh
hop                      # TUI
hop shop checkout        # serve shop.test from the worktree whose folder or branch matches "checkout"
hop shop main            # back to the main checkout
hop .                    # serve the worktree you are in (handy for agents)
hop shop checkout -s -i  # set it up and give it its own database first, then switch
hop ls                   # what every site serves, and what each worktree is missing
hop info                 # the site and worktree of this folder: served, missing, database (for scripts and agents)

hop new shop fix-login -i --switch   # new worktree on a new branch, set up, own database, served
hop rm  shop fix-login               # remove it (branch kept), drop its database, serve main if it was served
hop rm  shop fix-login -D            # … and delete the branch too
hop clone blog redesign --switch     # new worktree + a copy of every gitignored file of main, no setup needed
hop untracked [site] [tree]          # the same copy into an existing worktree (--all: untracked files too)

hop setup [site] [tree]  # copy config + clone/install dependencies + build assets
hop env   [site] [tree]  # copy the gitignored config from the main tree (never overwrites)
hop deps  [site] [tree]  # clone vendor/node_modules from the main tree, then install
hop build [site] [tree]  # build assets
hop shell [site] [tree]  # shell in the tree's app folder
hop fork  [site] [tree]  # open the worktree in your git client
hop path  [site]         # the folder the site serves now
hop open  [site]         # open the site's url

hop isolate [site] [tree]   # give the worktree its own copy of the main database (--refresh: copy again)
hop share   [site] [tree]   # back to the main database; drops the copy (--keep keeps it)
hop db      [site]          # which database each worktree uses
hop doctor  [site]          # links, setup, databases; offers to drop databases of removed worktrees (-y)
```

Tree names match on the worktree folder or the branch. An exact match beats a suffix, a suffix beats a prefix, and a prefix beats a substring, so `925` picks `app-925` over `app-925-staging`. Without a tree, helpers use the worktree you are in, or else the one the site serves.

`deps` starts by cloning `vendor` and `node_modules` from the main tree with `clonefile(2)`. That is copy-on-write, so 600 MB of `node_modules` clones in a third of a second and takes no extra disk space. The install that follows only has to reconcile what the branch changed. They are real copies, not symlinks, so the autoloader points at the worktree's own code.

### Sites hop has no recipe for

`hop clone` (or `c`) makes the worktree and then copies every gitignored path of the main checkout into it: `vendor/`, `node_modules/`, `.env`, `storage/`, built assets, whatever the site needs. A Statamic or WordPress site runs as is, without hop knowing its setup. The copies are APFS clones, so even large folders copy in a moment and take no extra disk. It does not overwrite what the new worktree already has.

- Untracked files that are not ignored are usually work in progress, so they stay behind unless you pass `--all`.
- Worktrees inside the main checkout (`.claude/worktrees/…`) are skipped.
- A symlink is copied as a link. One that points into the main checkout by absolute path (`public/storage` from `artisan storage:link`) is re-pointed into the new worktree.

After `build`, `deps` or `setup`, hop lists the files the command changed in the worktree (a build that rewrites committed assets, say), so they don't get committed by accident.

## Per-worktree databases

By default a worktree uses the main tree's database. `hop isolate` (or `i`) gives it its own:

1. It reads the connection from the main tree's config file (`[site.db]`). When the file sets no port, it uses `default_port`, and `hop doctor` warns if several MySQL servers run so the guess may be wrong. It finds the `mysql` and `mysqldump` clients next to the server listening on that port (DBngin installs one set per version), else on `PATH`.
2. It creates `<main database>__hop_<worktree folder>` on the same server, as the same user, and streams `mysqldump` of the main database into it.
3. It changes the database name in the worktree's own config file only. The main tree is never touched.

The config file can be a dotenv file (the last assignment wins, as in phpdotenv and Symfony Dotenv) or a PHP file of constants (`define('DB_NAME', '…')`, the first one wins). That covers apps whose dev config hardcodes the database instead of reading `.env`.

When a worktree is removed, its database stays behind. hop shows it as an orphan: the TUI warns and `X` drops it, and `hop doctor` offers to. hop only ever drops databases whose name carries the `__hop_` mark, and always asks first.

Caches, queues and sessions stored outside the database (Redis, say) are still shared with the main tree.

## Agent skill

`skills/hop/SKILL.md` teaches coding agents (Claude Code, Codex) to use hop:
- run `hop info` after making or entering a worktree
- set the worktree up, then offer to serve it, switching only when you agree
- offer its own database for risky data work
- remove worktrees with `hop rm`, and clean up with `hop doctor`
- never open the TUI

Install it where your agent reads skills, for example:

```sh
mkdir -p ~/.agents/skills/hop && cp skills/hop/SKILL.md ~/.agents/skills/hop/   # Codex and other agents
ln -s ../../.agents/skills/hop ~/.claude/skills/hop                             # Claude Code
```

## Notes

- Switching reloads every running Herd PHP-FPM version. Long requests in flight on any Herd site at that moment are cut off.
- Herd's nginx config for a site may hardcode the checkout path in custom `location` blocks. To make those follow the switch too, point them through the link (`.../valet/Sites/<name>/...`).
- A site hop links for the first time is plain http until you run `herd secure <name>` once.

## License

MIT
