# hop

Serve any git worktree of a project through its [Laravel Herd](https://herd.laravel.com) site, and switch between them in about 0.1 seconds, without restarting Herd.

If your agents work in worktrees and you test in the browser through a fixed hostname (`shop.test`, or a Cloudflare tunnel in front of it), `hop` points that hostname at whichever worktree you want to try.

```
 hop  1 shop   2 blog
 shop.test → feature-checkout  agent/checkout-redesign
 https://shop-dev.example.com
┌ worktrees ─────────────────────────────────────────────────────────────────────────┐
│    tree                   branch                    env vendor node built chg  commit      │
│    shop main              main                       ✓   ✓      ✓    ✓    –    2 hours     │
│› ● feature-checkout       agent/checkout-redesign    ✓   ✓      ✓    ✓    3    20 minutes  │
│    fix-invoices           agent/fix-invoices         ✗   ✗      ✗    ✗    –    1 day       │
└────────────────────────────────────────────────────────────────────────────────────┘
 ⏎ switch m main s setup e env d deps b build o/O open url/.test f fork t shell r refresh ⇥ site q quit
```

## How it works

A linked Herd site is a symlink, `~/Library/Application Support/Herd/config/valet/Sites/<name>`, and Herd's router resolves it on every request. `hop` re-points that link atomically: it creates a new link and renames it over the old one.

The only thing in the way is PHP's realpath cache, which remembers where the link pointed for up to 120 seconds. To clear it, `hop` sends a graceful reload (`SIGUSR2`) to Herd's running PHP-FPM masters. It finds them through Herd's PID files and checks them against `ps`. The next request is served by the new tree. Nginx and Herd are never restarted.

## Install

```sh
cargo install --git https://github.com/filipac/hop
```

macOS only: it uses Herd's paths and APFS clones.

## Configure

Create `~/.config/hop/config.toml` (or point `$HOP_CONFIG` at another file), with one `[[site]]` per Herd site:

```toml
[[site]]
name    = "shop"                         # the Herd site: Sites/shop, shop.test
repo    = "~/Code/shop"                  # any checkout of the repo; worktrees are found with git
app     = ["."]                          # the folder Herd serves inside each worktree (first that exists)
url     = "https://shop-dev.example.com" # what `o` opens, e.g. your tunnel; default https://shop.test
aliases = ["s"]
copy    = [".env"]                       # gitignored files copied from the main tree
clone   = ["vendor", "node_modules"]     # APFS-cloned from the main tree when missing
install = ["composer install --no-interaction", "npm install --no-audit --no-fund"]
build   = ["npm run build"]
built   = "public/build/manifest.json"   # exists once the assets are built
```

For a monorepo, list the app folder: `app = ["apps/web", "."]`. The first folder that exists in a worktree wins, so older branches with a different layout still work.

These settings are optional, shown with their defaults:

```toml
herd_sites = "~/Library/Application Support/Herd/config/valet/Sites"
herd_pids  = "~/Library/Application Support/Herd/.pid"
reload_fpm = true
tld        = "test"
git_app    = "Fork"   # the app `f` / `hop fork` opens a worktree in (open -a <git_app>), e.g. "Tower"
```

The site has to be linked once (`herd link shop`). After that, `hop` re-points it.

## Use

```sh
hop                      # interactive picker
hop shop checkout        # serve shop.test from the worktree whose folder or branch matches "checkout"
hop shop main            # back to the main checkout
hop .                    # serve the worktree you are in (handy for agents)
hop shop checkout -s     # set the worktree up first, then switch
hop ls                   # what every site serves, and what each worktree is missing

hop setup [site] [tree]  # copy config + clone/install dependencies + build assets
hop env   [site] [tree]  # copy the gitignored config from the main tree (never overwrites)
hop deps  [site] [tree]  # clone vendor/node_modules from the main tree, then install
hop build [site] [tree]  # build assets
hop shell [site] [tree]  # shell in the tree's app folder
hop fork  [site] [tree]  # open the worktree in your git client (key `f` in the TUI)
hop path  [site]         # the folder the site serves now
hop open  [site]         # open the site's url
```

Tree names match on the worktree folder or the branch. An exact match beats a suffix, a suffix beats a prefix, and a prefix beats a substring, so `925` picks `app-925` over `app-925-staging`. Without a tree, helpers use the worktree you are in, or else the one the site serves.

`deps` starts by cloning `vendor` and `node_modules` from the main tree with `clonefile(2)`. That is copy-on-write, so 600 MB of `node_modules` clones in a third of a second and takes no extra disk space. The install that follows only has to reconcile what the branch changed. They are real copies, not symlinks, so the autoloader points at the worktree's own code.

## Notes

- Switching reloads every running Herd PHP-FPM version. Long requests in flight on any Herd site at that moment are cut off.
- Herd's nginx config for a site may hardcode the checkout path in custom `location` blocks. To make those follow the switch too, point them through the link (`.../valet/Sites/<name>/...`).
- Each worktree uses its own `.env`. `hop env` copies it from the main tree, so by default the worktree shares the main tree's database.

## License

MIT
