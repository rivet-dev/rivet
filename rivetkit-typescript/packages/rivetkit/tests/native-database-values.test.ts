import { describe, expect, it } from "vitest";
import {
	type JsNativeDatabaseLike,
	type NativeBindParam,
	wrapJsNativeDatabase,
} from "@/common/database/native-database";

type ExecuteCall = {
	sql: string;
	params: NativeBindParam[] | null | undefined;
};

function createDatabase(
	onExecute?: (
		sql: string,
		params?: NativeBindParam[] | null,
	) => {
		columns: string[];
		rows: unknown[][];
		changes: number;
		lastInsertRowId?: number | bigint | null;
	},
) {
	const calls: ExecuteCall[] = [];
	const database: JsNativeDatabaseLike = {
		exec: async () => ({ columns: [], rows: [] }),
		execute: async (sql, params) => {
			calls.push({ sql, params });
			return (
				onExecute?.(sql, params) ?? {
					columns: [],
					rows: [],
					changes: 0,
				}
			);
		},
		beginTransaction: async () => ({
			exec: async () => ({ columns: [], rows: [] }),
			execute: async () => ({
				columns: [],
				rows: [],
				changes: 0,
			}),
			commit: async () => {},
			rollback: async () => {},
		}),
		query: async () => ({ columns: [], rows: [] }),
		run: async () => ({ changes: 0 }),
		close: async () => {},
	};
	return { database, calls };
}

describe("native SQLite value transfer", () => {
	it("sends bigint bindings as exact decimal strings", async () => {
		const { database, calls } = createDatabase();
		const wrapped = wrapJsNativeDatabase(database);

		await wrapped.execute("SELECT ?", [
			9_007_199_254_740_993n,
			-9_223_372_036_854_775_808n,
		]);

		expect(calls[0].params).toEqual([
			{ kind: "int", intStringValue: "9007199254740993" },
			{ kind: "int", intStringValue: "-9223372036854775808" },
		]);
	});

	it("sends named bigint bindings and keeps safe integer bindings numeric", async () => {
		const { database, calls } = createDatabase();
		const wrapped = wrapJsNativeDatabase(database);

		await wrapped.execute("SELECT :large, :small, :ratio", {
			large: 9_223_372_036_854_775_807n,
			small: 42,
			ratio: 1.5,
		});

		expect(calls[0].params).toEqual([
			{ kind: "int", intStringValue: "9223372036854775807" },
			{ kind: "int", intValue: 42 },
			{ kind: "float", floatValue: 1.5 },
		]);
	});

	it("rejects integers outside SQLite or JS safe ranges", async () => {
		const { database } = createDatabase();
		const wrapped = wrapJsNativeDatabase(database);

		await expect(wrapped.execute("SELECT ?", [2n ** 63n])).rejects.toThrow(
			RangeError,
		);
		await expect(
			wrapped.execute("SELECT ?", [-(2n ** 63n) - 1n]),
		).rejects.toThrow(RangeError);
		await expect(
			wrapped.execute("SELECT ?", [9_007_199_254_740_992]),
		).rejects.toThrow(RangeError);
	});

	it("returns bigint rows and last insert rowids unchanged", async () => {
		const { database } = createDatabase((sql) => {
			if (sql.startsWith("INSERT")) {
				return {
					columns: [],
					rows: [],
					changes: 1,
					lastInsertRowId: 9_007_199_254_740_993n,
				};
			}
			return {
				columns: ["id", "blob"],
				rows: [[9_007_199_254_740_993n, Buffer.from([1, 2, 3])]],
				changes: 0,
			};
		});
		const wrapped = wrapJsNativeDatabase(database);

		await wrapped.execute("INSERT INTO items VALUES (1)");
		const inserted = await wrapped.execute(
			"SELECT last_insert_rowid() AS id",
		);
		expect(inserted.rows).toEqual([[9_007_199_254_740_993n]]);

		const rows = await wrapped.execute("SELECT id, blob FROM items");
		expect(rows.rows[0][0]).toBe(9_007_199_254_740_993n);
		expect(rows.rows[0][1]).toEqual(Buffer.from([1, 2, 3]));
	});
});
