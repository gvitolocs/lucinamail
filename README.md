# LucinaMail

Privacy-first desktop mail for the Lucina stack. The normative specification is [`docs/CONTRACTS.md`](docs/CONTRACTS.md). That file is the plan: each contract is one Qoder-free lane, in its own worktree, and the main checkout is not a work area.

Build and test with [blaze](https://github.com), never Cargo, and never a `target/` directory on nezopt's root disk:

```sh
blaze check
blaze test -p mail-core
```

The repository lives only at `/home/nez/Projects/Lucina/LucinaMail` on nezopt.
