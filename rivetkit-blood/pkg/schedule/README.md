# schedule

Pure-Blood, zero-allocation, composable retry and repeat schedules with an inline fixed-capacity AST, epoch-stamped state bound into `Driver`, saturating `u64` nanosecond math, deterministic jitter, and no capabilities or FFI (`caps: []`).

## Files

- `schedule.blood` — schedule AST and combinators
- `driver.blood`, `run.blood` — epoch-stamped execution driver and runner helpers (`retry`, `retry_if`, `retry_with_hint`, `retry_with`, `retry_with_budget`); `retry_with_budget` charges budget tokens only for `Step.Continue` retries, never the terminal `Step.Done` failure
- `budget.blood` — zero-allocation inline-atomic `RetryBudget` token bucket borrowed directly by `retry_with_budget`; wrap it in `Shared.new(budget)` when escaping ownership is needed
- `cron.blood`, `cron/parse.blood`, `cron/search.blood`, `math.blood` — cron schedules and saturating nanosecond math

## Tests

```sh
blood check pkg/schedule/
blood test pkg/schedule/
```
