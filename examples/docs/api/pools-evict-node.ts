const endpoint = "https://api.rivet.dev";
const namespace = process.env.RIVET_NAMESPACE ?? "default";
const token = process.env.RIVET_TOKEN ?? "";
const pool = process.env.RIVET_POOL ?? "default";
const node = process.env.RIVET_NODE ?? "";

const params = new URLSearchParams({ namespace });
const response = await fetch(
	`${endpoint}/pools/${encodeURIComponent(pool)}/nodes/${encodeURIComponent(node)}/evict?${params}`,
	{
		method: "POST",
		headers: { Authorization: `Bearer ${token}` },
	},
);
console.log(response.status);

export {};
