# Changelog

## [0.4.0](https://github.com/jdx/entrepot/compare/v0.3.0...v0.4.0) - 2027-01-01

### Added

- Check Windows machines too ([#38](https://github.com/jdx/entrepot/pull/38))
- Fetch a newer mise when the worker's is too old ([#36](https://github.com/jdx/entrepot/pull/36))
- Delete only this worktree's copy by default ([#34](https://github.com/jdx/entrepot/pull/34))

## [0.3.0] - 2026-12-31

### Added

- *(health)* move the hub's status to /health ([#31](https://github.com/jdx/entrepot/pull/31))
- *(health)* check Macs too, and show all machines on a page ([#32](https://github.com/jdx/entrepot/pull/32))

## [0.2.0] - 2026-12-31

### Added

- *(health)* check a machine every minute and mail when something is wrong ([#29](https://github.com/jdx/entrepot/pull/29))

### Fixed

- *(ci)* let only the job that needs octroi's token get it ([#26](https://github.com/jdx/entrepot/pull/26))

### Other

- wait for entrepot to be ready in two tests that fail on a slow Mac ([#23](https://github.com/jdx/entrepot/pull/23))
- *(agents)* make .claude/skills a link to .agents/skills ([#27](https://github.com/jdx/entrepot/pull/27))
- move octroi to a commit that tries again when revoking fails ([#28](https://github.com/jdx/entrepot/pull/28))

## [0.1.0] - 2026-12-30

### Added

- *(snapshot)* take exact snapshots of a worktree and apply them ([#3](https://github.com/jdx/entrepot/pull/3))
- *(run)* run commands on another machine ([#4](https://github.com/jdx/entrepot/pull/4))
- *(disk)* reserve space for runs and account for what stays ([#5](https://github.com/jdx/entrepot/pull/5))
- *(run)* say when a command certainly did not start, and limit the wait ([#9](https://github.com/jdx/entrepot/pull/9))
- *(worker)* find and end a run's processes on macOS ([#11](https://github.com/jdx/entrepot/pull/11))
- *(run)* copy the program for macOS to a worker that needs it ([#15](https://github.com/jdx/entrepot/pull/15))
- *(run)* choose a worker by its system with --needs ([#16](https://github.com/jdx/entrepot/pull/16))
- *(hold)* run a command here while it holds a slot of the worker ([#17](https://github.com/jdx/entrepot/pull/17))
- *(skill)* tell agents how to use entrepot ([#21](https://github.com/jdx/entrepot/pull/21))

### Fixed

- *(run)* report an interrupt that also ends ssh as an interrupt ([#7](https://github.com/jdx/entrepot/pull/7))
- *(run)* keep first runs of a new version and mise failures from looking like failed commands ([#12](https://github.com/jdx/entrepot/pull/12))
- *(snapshot)* refuse names that the worker's disk can't tell apart ([#14](https://github.com/jdx/entrepot/pull/14))

### Other

- Initial commit
- set up the repository and describe the design ([#1](https://github.com/jdx/entrepot/pull/1))
- set up Entire and keep Clippy out of the Git hooks ([#2](https://github.com/jdx/entrepot/pull/2))
- migrate from eyre to jdx-err ([#6](https://github.com/jdx/entrepot/pull/6))
- say that this is a personal project ([#8](https://github.com/jdx/entrepot/pull/8))
- *(deps)* update usage to v8 ([#13](https://github.com/jdx/entrepot/pull/13))
- test on macOS once a day ([#18](https://github.com/jdx/entrepot/pull/18))
- *(run)* wait for a worker to kill on slow machines ([#20](https://github.com/jdx/entrepot/pull/20))
- prepare releases with a signed packslip ([#22](https://github.com/jdx/entrepot/pull/22))
- get the release token from octroi ([#24](https://github.com/jdx/entrepot/pull/24))
