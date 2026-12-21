# Ada Accumulation

Ada Accumulation is a local-first cryptocurrency trading research and
automation project.

The research objective is to evaluate whether an active strategy can
accumulate more ADA than comparable passive holding while measuring
drawdown and financial risk in EUR.

The initial research scope is ADA/EUR, with BTC/EUR as market context.

## Current status

This repository establishes project governance and repository hygiene.
It contains no trading implementation, exchange connection, portfolio
ingestion or execution capability. No investment outcome is guaranteed.

## Working with the repository

Read [AGENTS.md](AGENTS.md) for project instructions. The governing
Analytic Programming protocol is pinned through the `.ap` Git submodule.

Clone with the pinned dependency:

```sh
git clone --recurse-submodules https://github.com/cisarik/ada-accumulation.git
cd ada-accumulation
./.ap/ap doctor
```

After an ordinary clone, initialize the missing submodule from the project
root:

```sh
git submodule update --init --recursive
./.ap/ap doctor
```

Keep credentials, personal financial data and generated research artifacts
out of version control. See [AGENTS.md](AGENTS.md) for the applicable rules.
