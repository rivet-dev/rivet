package rivetkit

import (
	"context"
	"encoding/json"
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// Schedule runs actions later: once after a delay or at a time, through
// After and At. Scheduled actions receive their arguments like a client call
// and run without a connection.
type Schedule struct {
	core   *actorCore
	handle uint64
}

// Schedule returns the actor's one-shot scheduler.
func (c *Context) Schedule() *Schedule {
	return &Schedule{core: c.core, handle: c.handle}
}

// ScheduledEvent describes a pending scheduled action.
type ScheduledEvent struct {
	ID     string `json:"id"`
	Action string `json:"action"`
	// Args is the CBOR encoding of the action's argument list, as it was
	// scheduled.
	Args  []byte `json:"args"`
	RunAt int64  `json:"runAt"`
}

// RunTime is RunAt as a time.
func (e ScheduledEvent) RunTime() time.Time {
	return time.UnixMilli(e.RunAt)
}

// After schedules an action to run after delay and returns the event id. The
// action is given as a method expression, the same way it is registered:
//
//	id, err := rivetkit.After(ctx, ctx.Schedule(), time.Minute, (*Counter).Increment, IncrementArgs{Amount: 1})
func After[A, In, Out any](ctx context.Context, s *Schedule, delay time.Duration, m func(A, *Context, In) (Out, error), in In) (string, error) {
	name, args, err := scheduled(m, in)
	if err != nil {
		return "", err
	}
	result, err := s.core.rt.Op(ctx, func(tag uint64) error {
		return s.core.rt.ScheduleAfter(s.handle, uint64(delay.Milliseconds()), name, args, tag)
	})
	if err != nil {
		return "", err
	}
	return string(result.Bytes), nil
}

// At schedules an action to run at a time and returns the event id. See
// After.
func At[A, In, Out any](ctx context.Context, s *Schedule, at time.Time, m func(A, *Context, In) (Out, error), in In) (string, error) {
	name, args, err := scheduled(m, in)
	if err != nil {
		return "", err
	}
	result, err := s.core.rt.Op(ctx, func(tag uint64) error {
		return s.core.rt.ScheduleAt(s.handle, at.UnixMilli(), name, args, tag)
	})
	if err != nil {
		return "", err
	}
	return string(result.Bytes), nil
}

func scheduled(m any, in any) (string, []byte, error) {
	name, err := abi.MethodWireName(m)
	if err != nil {
		return "", nil, err
	}
	args, err := encodeArgs(in)
	if err != nil {
		return "", nil, err
	}
	return name, args, nil
}

// Cancel removes a scheduled event and reports whether one was removed.
func (s *Schedule) Cancel(ctx context.Context, eventID string) (bool, error) {
	result, err := s.core.rt.Op(ctx, func(tag uint64) error {
		return s.core.rt.ScheduleCancel(s.handle, eventID, tag)
	})
	if err != nil {
		return false, err
	}
	return result.Flag, nil
}

// Get returns a scheduled event, or nil when none has that id.
func (s *Schedule) Get(ctx context.Context, eventID string) (*ScheduledEvent, error) {
	result, err := s.core.rt.Op(ctx, func(tag uint64) error {
		return s.core.rt.ScheduleGet(s.handle, eventID, tag)
	})
	if err != nil {
		return nil, err
	}
	var event *ScheduledEvent
	if err := json.Unmarshal([]byte(result.JSON), &event); err != nil {
		return nil, err
	}
	return event, nil
}

// List returns every pending scheduled event.
func (s *Schedule) List(ctx context.Context) ([]ScheduledEvent, error) {
	result, err := s.core.rt.Op(ctx, func(tag uint64) error {
		return s.core.rt.ScheduleList(s.handle, tag)
	})
	if err != nil {
		return nil, err
	}
	var events []ScheduledEvent
	if err := json.Unmarshal([]byte(result.JSON), &events); err != nil {
		return nil, err
	}
	return events, nil
}

// Cron runs actions on a schedule: a cron expression through CronSet or a
// fixed interval through Every.
type Cron struct {
	core   *actorCore
	handle uint64
}

// Cron returns the actor's recurring scheduler.
func (c *Context) Cron() *Cron {
	return &Cron{core: c.core, handle: c.handle}
}

// CronOption configures a cron job.
type CronOption func(*cronOptions)

type cronOptions struct {
	timezone   *string
	maxHistory *int64
}

// CronTimezone sets the IANA time zone a cron expression is evaluated in;
// the default is UTC.
func CronTimezone(name string) CronOption {
	return func(o *cronOptions) { o.timezone = &name }
}

// CronMaxHistory bounds the fire records kept for the job.
func CronMaxHistory(n int) CronOption {
	return func(o *cronOptions) {
		limit := int64(n)
		o.maxHistory = &limit
	}
}

// CronJob describes a recurring job.
type CronJob struct {
	Name       string  `json:"name"`
	Kind       string  `json:"kind"`
	Action     string  `json:"action"`
	Args       []byte  `json:"args"`
	NextRunAt  int64   `json:"nextRunAt"`
	LastRunAt  *int64  `json:"lastRunAt"`
	Expression *string `json:"expression"`
	Timezone   *string `json:"timezone"`
	IntervalMs *int64  `json:"intervalMs"`
	MaxHistory int64   `json:"maxHistory"`
}

// CronFire is one recorded run of a job.
type CronFire struct {
	Action      string         `json:"action"`
	ScheduledAt int64          `json:"scheduledAt"`
	FiredAt     int64          `json:"firedAt"`
	FinishedAt  *int64         `json:"finishedAt"`
	Result      string         `json:"result"`
	Error       *CronFireError `json:"error"`
}

// CronFireError is the error of a failed run.
type CronFireError struct {
	Group   string `json:"group"`
	Code    string `json:"code"`
	Message string `json:"message"`
}

// CronSet creates or replaces a job that runs an action on a cron
// expression. The action is a method expression, as in After.
func CronSet[A, In, Out any](ctx context.Context, c *Cron, name, expression string, m func(A, *Context, In) (Out, error), in In, opts ...CronOption) error {
	var o cronOptions
	for _, opt := range opts {
		opt(&o)
	}
	action, args, err := scheduled(m, in)
	if err != nil {
		return err
	}
	_, err = c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronSet(c.handle, name, expression, o.timezone, action, args, o.maxHistory, tag)
	})
	return err
}

// Every creates or replaces a job that runs an action at a fixed interval.
// The runtime accepts intervals of five seconds and longer.
func Every[A, In, Out any](ctx context.Context, c *Cron, name string, interval time.Duration, m func(A, *Context, In) (Out, error), in In, opts ...CronOption) error {
	var o cronOptions
	for _, opt := range opts {
		opt(&o)
	}
	action, args, err := scheduled(m, in)
	if err != nil {
		return err
	}
	_, err = c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronEvery(c.handle, name, interval.Milliseconds(), action, args, o.maxHistory, tag)
	})
	return err
}

// Get returns a job, or nil when none has that name.
func (c *Cron) Get(ctx context.Context, name string) (*CronJob, error) {
	result, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronGet(c.handle, name, tag)
	})
	if err != nil {
		return nil, err
	}
	var job *CronJob
	if err := json.Unmarshal([]byte(result.JSON), &job); err != nil {
		return nil, err
	}
	return job, nil
}

// List returns every job.
func (c *Cron) List(ctx context.Context) ([]CronJob, error) {
	result, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronList(c.handle, tag)
	})
	if err != nil {
		return nil, err
	}
	var jobs []CronJob
	if err := json.Unmarshal([]byte(result.JSON), &jobs); err != nil {
		return nil, err
	}
	return jobs, nil
}

// Delete removes a job and reports whether one was removed.
func (c *Cron) Delete(ctx context.Context, name string) (bool, error) {
	result, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronDelete(c.handle, name, tag)
	})
	if err != nil {
		return false, err
	}
	return result.Flag, nil
}

// History returns a job's recorded runs, newest first; limit of zero returns
// the default count.
func (c *Cron) History(ctx context.Context, name string, limit int) ([]CronFire, error) {
	var limitPtr *int64
	if limit > 0 {
		l := int64(limit)
		limitPtr = &l
	}
	result, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.CronHistory(c.handle, name, limitPtr, tag)
	})
	if err != nil {
		return nil, err
	}
	var fires []CronFire
	if err := json.Unmarshal([]byte(result.JSON), &fires); err != nil {
		return nil, err
	}
	return fires, nil
}
