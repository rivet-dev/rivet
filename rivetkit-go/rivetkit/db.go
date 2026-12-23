package rivetkit

import (
	"context"
	"errors"
	"fmt"
	"reflect"
	"strconv"
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// ErrNoRows is returned by Row.Scan when the query matched nothing.
var ErrNoRows = errors.New("rivetkit: no rows in result set")

// DB runs SQL in the actor's own SQLite database, the Go form of the Rust
// `Ctx::sql`. Every call takes the handler's context; cancelling it aborts
// the statement in core. Parameters are positional `?` placeholders bound
// from Go values: integers, floats, bool, string, []byte, time.Time and nil.
type DB struct {
	core   *actorCore
	handle uint64
}

// DB returns the actor's database.
func (c *Context) DB() *DB {
	return &DB{core: c.core, handle: c.handle}
}

// Result is the outcome of a statement that returns no rows.
type Result struct {
	// RowsAffected is the number of rows the statement changed.
	RowsAffected int64
	// LastInsertID is the rowid of the last inserted row, or zero when the
	// statement inserted nothing.
	LastInsertID int64
}

// Statement is one statement of a Batch.
type Statement struct {
	SQL  string
	Args []any
}

func resultOf(r abi.SQLResult) Result {
	out := Result{RowsAffected: r.Changes}
	if r.HasLastInsertRowID {
		out.LastInsertID = r.LastInsertRowID
	}
	return out
}

func firstSQL(result *abi.OpResult) (abi.SQLResult, error) {
	if len(result.SQL) == 0 {
		return abi.SQLResult{}, errors.New("rivetkit: statement returned no result")
	}
	return result.SQL[0], nil
}

// Exec runs one statement with bound parameters and reports what it changed.
// With no parameters the string may be a multi-statement script, which is
// how schemas are applied.
func (db *DB) Exec(ctx context.Context, query string, args ...any) (Result, error) {
	return exec(ctx, db.core, func(tag uint64, params []abi.SQLValue) error {
		if params == nil {
			return db.core.rt.SQLExec(db.handle, query, tag)
		}
		return db.core.rt.SQLExecute(db.handle, query, params, tag)
	}, args)
}

// Query runs a statement and returns every row it produced. Core answers with
// the whole result in one reply, so Rows is fully loaded and has no Close.
func (db *DB) Query(ctx context.Context, query string, args ...any) (*Rows, error) {
	return queryRows(ctx, db.core, func(tag uint64, params []abi.SQLValue) error {
		return db.core.rt.SQLExecute(db.handle, query, params, tag)
	}, args)
}

// QueryRow runs a statement expected to return one row. Scan on the result
// returns ErrNoRows when it returned none, which includes a `RETURNING`
// clause that matched nothing.
func (db *DB) QueryRow(ctx context.Context, query string, args ...any) *Row {
	rows, err := db.Query(ctx, query, args...)
	return &Row{rows: rows, err: err}
}

// Batch runs statements in order in one round trip to core and returns one
// Result per statement.
func (db *DB) Batch(ctx context.Context, statements ...Statement) ([]Result, error) {
	stmts := make([]abi.SQLStatement, len(statements))
	for i, s := range statements {
		params, err := bindValues(s.Args)
		if err != nil {
			return nil, err
		}
		stmts[i] = abi.SQLStatement{SQL: s.SQL, Params: params}
	}
	result, err := db.core.rt.Op(ctx, func(tag uint64) error {
		return db.core.rt.SQLExecuteBatch(db.handle, stmts, tag)
	})
	if err != nil {
		return nil, err
	}
	results := make([]Result, len(result.SQL))
	for i, r := range result.SQL {
		results[i] = resultOf(r)
	}
	return results, nil
}

// TxOption configures Tx.
type TxOption func(*txOptions)

type txOptions struct {
	name    string
	timeout time.Duration
}

// TxName labels the transaction in core's profiling.
func TxName(name string) TxOption {
	return func(o *txOptions) { o.name = name }
}

// TxTimeout bounds how long the transaction may stay open; zero takes core's
// default.
func TxTimeout(d time.Duration) TxOption {
	return func(o *txOptions) { o.timeout = d }
}

// Tx runs fn in a transaction, the Go form of the Rust `SqliteDbExt::
// transaction`: it commits when fn returns nil and rolls back when fn
// returns an error or panics. Statements inside fn go through the Tx it
// receives; the transaction is pinned to a writer in core.
func (db *DB) Tx(ctx context.Context, fn func(*Tx) error, opts ...TxOption) (err error) {
	var o txOptions
	for _, opt := range opts {
		opt(&o)
	}
	var timeoutMs uint64
	if o.timeout > 0 {
		timeoutMs = uint64(o.timeout.Milliseconds())
	}
	result, err := db.core.rt.Op(ctx, func(tag uint64) error {
		return db.core.rt.SQLBeginTransaction(db.handle, timeoutMs, o.name, tag)
	})
	if err != nil {
		return err
	}
	tx := &Tx{core: db.core, handle: result.Handle}
	defer func() { _ = db.core.rt.SQLTxRelease(tx.handle) }()

	finished := false
	defer func() {
		if finished {
			return
		}
		// fn panicked: roll back, then let the panic continue to the hook
		// guard, which turns it into an error for the caller.
		_, _ = db.core.rt.Op(context.Background(), func(tag uint64) error {
			return db.core.rt.SQLTxRollback(tx.handle, tag)
		})
	}()
	fnErr := fn(tx)
	finished = true
	if fnErr != nil {
		_, _ = db.core.rt.Op(context.Background(), func(tag uint64) error {
			return db.core.rt.SQLTxRollback(tx.handle, tag)
		})
		return fnErr
	}
	_, err = db.core.rt.Op(ctx, func(tag uint64) error {
		return db.core.rt.SQLTxCommit(tx.handle, tag)
	})
	if err != nil {
		_, _ = db.core.rt.Op(context.Background(), func(tag uint64) error {
			return db.core.rt.SQLTxRollback(tx.handle, tag)
		})
		return err
	}
	return nil
}

// Tx is an open transaction. It has the same Exec, Query and QueryRow as DB.
type Tx struct {
	core   *actorCore
	handle uint64
}

// Exec runs one statement in the transaction; see DB.Exec.
func (tx *Tx) Exec(ctx context.Context, query string, args ...any) (Result, error) {
	return exec(ctx, tx.core, func(tag uint64, params []abi.SQLValue) error {
		if params == nil {
			return tx.core.rt.SQLTxExec(tx.handle, query, tag)
		}
		return tx.core.rt.SQLTxExecute(tx.handle, query, params, tag)
	}, args)
}

// Query runs a statement in the transaction; see DB.Query.
func (tx *Tx) Query(ctx context.Context, query string, args ...any) (*Rows, error) {
	return queryRows(ctx, tx.core, func(tag uint64, params []abi.SQLValue) error {
		return tx.core.rt.SQLTxExecute(tx.handle, query, params, tag)
	}, args)
}

// QueryRow runs a statement in the transaction; see DB.QueryRow.
func (tx *Tx) QueryRow(ctx context.Context, query string, args ...any) *Row {
	rows, err := tx.Query(ctx, query, args...)
	return &Row{rows: rows, err: err}
}

type submitSQL func(tag uint64, params []abi.SQLValue) error

func exec(ctx context.Context, core *actorCore, submit submitSQL, args []any) (Result, error) {
	params, err := bindValues(args)
	if err != nil {
		return Result{}, err
	}
	result, err := core.rt.Op(ctx, func(tag uint64) error { return submit(tag, params) })
	if err != nil {
		return Result{}, err
	}
	first, err := firstSQL(result)
	if err != nil {
		return Result{}, err
	}
	return resultOf(first), nil
}

func queryRows(ctx context.Context, core *actorCore, submit submitSQL, args []any) (*Rows, error) {
	params, err := bindValues(args)
	if err != nil {
		return nil, err
	}
	if params == nil {
		// Reads with no parameters still take the single-statement path so
		// the rows come back; the script path returns only the last result.
		params = []abi.SQLValue{}
	}
	result, err := core.rt.Op(ctx, func(tag uint64) error { return submit(tag, params) })
	if err != nil {
		return nil, err
	}
	first, err := firstSQL(result)
	if err != nil {
		return nil, err
	}
	return &Rows{result: first, row: -1}, nil
}

// Rows is a fully loaded query result. Iterate with Next and Scan:
//
//	for rows.Next() {
//		if err := rows.Scan(&id, &name); err != nil {
//			return err
//		}
//	}
type Rows struct {
	result abi.SQLResult
	row    int
}

// Columns names the result columns in order.
func (r *Rows) Columns() []string {
	return append([]string(nil), r.result.Columns...)
}

// Len is the number of rows.
func (r *Rows) Len() int {
	return r.result.RowCount
}

// Next advances to the next row and reports whether there is one.
func (r *Rows) Next() bool {
	if r.row+1 >= r.result.RowCount {
		return false
	}
	r.row++
	return true
}

// Scan copies the current row's columns into dest, one pointer per column.
// Supported destinations are pointers to integer and float types, bool,
// string, []byte, time.Time (from RFC 3339 text or Unix milliseconds) and
// any, a pointer to a pointer of those for nullable columns, and any value
// with a `Scan(src any) error` method.
func (r *Rows) Scan(dest ...any) error {
	if r.row < 0 || r.row >= r.result.RowCount {
		return errors.New("rivetkit: Scan called without a current row; call Next first")
	}
	width := len(r.result.Columns)
	if len(dest) != width {
		return fmt.Errorf("rivetkit: Scan got %d destinations for %d columns", len(dest), width)
	}
	cells := r.result.Cells[r.row*width : (r.row+1)*width]
	for i, cell := range cells {
		if err := assign(dest[i], cell); err != nil {
			return fmt.Errorf("rivetkit: column %s: %w", r.result.Columns[i], err)
		}
	}
	return nil
}

// Row is the result of QueryRow.
type Row struct {
	rows *Rows
	err  error
}

// Scan copies the first row's columns into dest; see Rows.Scan. It returns
// ErrNoRows when the query matched nothing.
func (r *Row) Scan(dest ...any) error {
	if r.err != nil {
		return r.err
	}
	if !r.rows.Next() {
		return ErrNoRows
	}
	return r.rows.Scan(dest...)
}

// scanner is the database/sql Scanner contract without the import.
type scanner interface {
	Scan(src any) error
}

// cellValue is a cell as a plain Go value: nil, int64, float64, string or
// []byte.
func cellValue(cell abi.SQLValue) any {
	switch cell.Kind {
	case abi.SQLInteger:
		return cell.Int
	case abi.SQLFloat:
		return cell.Float
	case abi.SQLText:
		return string(cell.Bytes)
	case abi.SQLBlob:
		return append([]byte(nil), cell.Bytes...)
	}
	return nil
}

func assign(dest any, cell abi.SQLValue) error {
	if dest == nil {
		return errors.New("nil destination")
	}
	if s, ok := dest.(scanner); ok {
		return s.Scan(cellValue(cell))
	}
	rv := reflect.ValueOf(dest)
	if rv.Kind() != reflect.Pointer || rv.IsNil() {
		return fmt.Errorf("destination %T is not a non-nil pointer", dest)
	}
	elem := rv.Elem()
	// A pointer to a pointer is a nullable destination.
	if elem.Kind() == reflect.Pointer {
		if cell.Kind == abi.SQLNull {
			elem.Set(reflect.Zero(elem.Type()))
			return nil
		}
		if elem.IsNil() {
			elem.Set(reflect.New(elem.Type().Elem()))
		}
		return assign(elem.Interface(), cell)
	}
	if cell.Kind == abi.SQLNull {
		return fmt.Errorf("cannot scan NULL into %T; use a pointer destination", dest)
	}
	switch d := dest.(type) {
	case *any:
		*d = cellValue(cell)
		return nil
	case *string:
		switch cell.Kind {
		case abi.SQLText, abi.SQLBlob:
			*d = string(cell.Bytes)
		case abi.SQLInteger:
			*d = strconv.FormatInt(cell.Int, 10)
		case abi.SQLFloat:
			*d = strconv.FormatFloat(cell.Float, 'g', -1, 64)
		}
		return nil
	case *[]byte:
		if cell.Kind != abi.SQLText && cell.Kind != abi.SQLBlob {
			return fmt.Errorf("cannot scan %s into []byte", kindName(cell.Kind))
		}
		*d = append([]byte(nil), cell.Bytes...)
		return nil
	case *bool:
		n, err := cellInt(cell)
		if err != nil {
			return err
		}
		*d = n != 0
		return nil
	case *time.Time:
		switch cell.Kind {
		case abi.SQLText:
			t, err := time.Parse(time.RFC3339Nano, string(cell.Bytes))
			if err != nil {
				return err
			}
			*d = t
		case abi.SQLInteger:
			*d = time.UnixMilli(cell.Int)
		default:
			return fmt.Errorf("cannot scan %s into time.Time", kindName(cell.Kind))
		}
		return nil
	case *float64:
		f, err := cellFloat(cell)
		if err != nil {
			return err
		}
		*d = f
		return nil
	case *float32:
		f, err := cellFloat(cell)
		if err != nil {
			return err
		}
		*d = float32(f)
		return nil
	}
	switch elem.Kind() {
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		n, err := cellInt(cell)
		if err != nil {
			return err
		}
		if elem.OverflowInt(n) {
			return fmt.Errorf("%d overflows %s", n, elem.Type())
		}
		elem.SetInt(n)
		return nil
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		n, err := cellInt(cell)
		if err != nil {
			return err
		}
		if n < 0 || elem.OverflowUint(uint64(n)) {
			return fmt.Errorf("%d overflows %s", n, elem.Type())
		}
		elem.SetUint(uint64(n))
		return nil
	case reflect.String:
		elem.SetString(fmt.Sprint(cellValue(cell)))
		return nil
	}
	return fmt.Errorf("unsupported destination type %T", dest)
}

func cellInt(cell abi.SQLValue) (int64, error) {
	switch cell.Kind {
	case abi.SQLInteger:
		return cell.Int, nil
	case abi.SQLFloat:
		if cell.Float == float64(int64(cell.Float)) {
			return int64(cell.Float), nil
		}
		return 0, fmt.Errorf("cannot scan REAL %v into an integer", cell.Float)
	case abi.SQLText:
		return strconv.ParseInt(string(cell.Bytes), 10, 64)
	}
	return 0, fmt.Errorf("cannot scan %s into an integer", kindName(cell.Kind))
}

func cellFloat(cell abi.SQLValue) (float64, error) {
	switch cell.Kind {
	case abi.SQLInteger:
		return float64(cell.Int), nil
	case abi.SQLFloat:
		return cell.Float, nil
	case abi.SQLText:
		return strconv.ParseFloat(string(cell.Bytes), 64)
	}
	return 0, fmt.Errorf("cannot scan %s into a float", kindName(cell.Kind))
}

func kindName(kind abi.SQLKind) string {
	switch kind {
	case abi.SQLNull:
		return "NULL"
	case abi.SQLInteger:
		return "INTEGER"
	case abi.SQLFloat:
		return "REAL"
	case abi.SQLText:
		return "TEXT"
	case abi.SQLBlob:
		return "BLOB"
	}
	return "unknown"
}

func bindValue(v any) (abi.SQLValue, error) {
	switch x := v.(type) {
	case nil:
		return abi.SQLValue{Kind: abi.SQLNull}, nil
	case int64:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: x}, nil
	case int:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case int32:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case int16:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case int8:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case uint:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case uint32:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case uint16:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case uint8:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case uint64:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(x)}, nil
	case bool:
		if x {
			return abi.SQLValue{Kind: abi.SQLInteger, Int: 1}, nil
		}
		return abi.SQLValue{Kind: abi.SQLInteger, Int: 0}, nil
	case float64:
		return abi.SQLValue{Kind: abi.SQLFloat, Float: x}, nil
	case float32:
		return abi.SQLValue{Kind: abi.SQLFloat, Float: float64(x)}, nil
	case string:
		return abi.SQLValue{Kind: abi.SQLText, Bytes: []byte(x)}, nil
	case []byte:
		return abi.SQLValue{Kind: abi.SQLBlob, Bytes: x}, nil
	case time.Time:
		return abi.SQLValue{Kind: abi.SQLText, Bytes: []byte(x.UTC().Format(time.RFC3339Nano))}, nil
	}
	// Named integer, float, string and bool types bind as their underlying
	// kind.
	rv := reflect.ValueOf(v)
	switch rv.Kind() {
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: rv.Int()}, nil
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		return abi.SQLValue{Kind: abi.SQLInteger, Int: int64(rv.Uint())}, nil
	case reflect.Float32, reflect.Float64:
		return abi.SQLValue{Kind: abi.SQLFloat, Float: rv.Float()}, nil
	case reflect.String:
		return abi.SQLValue{Kind: abi.SQLText, Bytes: []byte(rv.String())}, nil
	case reflect.Bool:
		if rv.Bool() {
			return abi.SQLValue{Kind: abi.SQLInteger, Int: 1}, nil
		}
		return abi.SQLValue{Kind: abi.SQLInteger, Int: 0}, nil
	}
	return abi.SQLValue{}, fmt.Errorf("rivetkit: unsupported SQL parameter type %T", v)
}

// bindValues converts parameters; it returns nil for none so callers can
// pick the script path.
func bindValues(args []any) ([]abi.SQLValue, error) {
	if len(args) == 0 {
		return nil, nil
	}
	out := make([]abi.SQLValue, len(args))
	for i, arg := range args {
		value, err := bindValue(arg)
		if err != nil {
			return nil, err
		}
		out[i] = value
	}
	return out, nil
}
