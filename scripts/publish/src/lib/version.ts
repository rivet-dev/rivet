/**
 * Version management split across two surfaces:
 *
 * - `bumpPackageJsons` — rewrites every discovered publishable package.json
 *   `version` field and injects `optionalDependencies` on meta packages.
 *   Safe to call in CI on every run. Uses discovery as the source of truth.
 *   Does NOT touch Cargo.toml or non-discovered files.
 *
 * - `updateSourceFiles` — rewrites Cargo.toml workspace version, example
 *   dependency specs, and other non-package.json files. Called only by the
 *   local `cut-release.ts`. Intentionally does NOT rewrite `package.json`
 *   files — `bumpPackageJsons` owns that path in CI. This keeps the committed
 *   `package.json` files pristine (no injected optionalDependencies polluting
 *   dev installs) while still updating the Rust side.
 *
 * - `resolveVersion` / `shouldTagAsLatest` — semver helpers for the local cut.
 */
import * as fs from "node:fs/promises";
import { join, relative, resolve as resolvePath } from "node:path";
import { $ } from "execa";
import { glob } from "glob";
import * as semver from "semver";
import { scoped } from "./logger.js";
import { OSS_REPOSITORY } from "./repository.js";
import {
	buildMetaPlatformMap,
	discoverPackages,
	INDEPENDENT_VERSION_PACKAGES,
	type Package,
	readPackageJson,
} from "./packages.js";
import {
	packageFamily,
	scopedFamilies,
	type TargetGroup,
} from "./scope.js";

const log = scoped("version");

interface PackageJson {
	name?: string;
	version?: string;
	exports?: unknown;
	publishConfig?: { exports?: unknown };
	repository?: {
		type: "git";
		url: string;
		directory: string;
	};
	dependencies?: Record<string, string>;
	devDependencies?: Record<string, string>;
	peerDependencies?: Record<string, string>;
	optionalDependencies?: Record<string, string>;
}

const DEP_FIELDS = [
	"dependencies",
	"devDependencies",
	"peerDependencies",
	"optionalDependencies",
] as const;

/**
 * Read the pnpm default `catalog:` block from `pnpm-workspace.yaml`.
 *
 * Tiny hand-rolled reader (this package has no yaml dependency). Only the flat
 * default catalog is used here; named catalogs (`catalogs:`) are intentionally
 * unsupported and a `catalog:<name>` spec fails loudly in `resolveCatalogSpec`.
 */
async function loadDefaultCatalog(
	repoRoot: string,
): Promise<Record<string, string>> {
	let text: string;
	try {
		text = await fs.readFile(join(repoRoot, "pnpm-workspace.yaml"), "utf8");
	} catch {
		return {};
	}
	// The `catalog:` header plus its indented `pkg: "version"` entries, up to the
	// first blank/dedented line.
	const block = text.match(/^catalog:[ \t]*\n((?:[ \t]+\S.*\n?)*)/m);
	if (!block) return {};
	const catalog: Record<string, string> = {};
	for (const line of block[1].split("\n")) {
		const entry = line.match(/^\s+([\w@./-]+)\s*:\s*(\S.*?)\s*$/);
		if (entry) catalog[entry[1]] = entry[2].replace(/^["']|["']$/g, "");
	}
	return catalog;
}

/** Resolve a bare `catalog:` spec to a concrete version from the default catalog. */
function resolveCatalogSpec(
	catalog: Record<string, string>,
	spec: string,
	dep: string,
	pkgName: string,
): string {
	if (spec.slice("catalog:".length).trim() !== "") {
		throw new Error(
			`unsupported named catalog spec "${spec}" for ${pkgName} -> ${dep}; only the default catalog is supported`,
		);
	}
	const resolved = catalog[dep];
	if (!resolved) {
		throw new Error(
			`cannot resolve "${spec}" for ${pkgName} -> ${dep}: no entry for ${dep} in the default catalog of pnpm-workspace.yaml`,
		);
	}
	return resolved;
}

const PUBLISHED_RUST_WORKSPACE_DEPS = new Set([
	"rivet-error-macros",
	"rivet-error",
	"rivet-metrics",
	"rivet-util-serde",
	"sqlite_types",
	"sqlite-embedded",
	"rivet-envoy-protocol",
	"rivetkit-shared-types",
	"rivet-envoy-client",
	"rivetkit-actor-persist",
	"rivetkit-client-protocol",
	"rivetkit-inspector-protocol",
	"rivetkit-client",
	"rivetkit-core",
	"rivetkit-engine-process",
	"rivetkit",
]);

export interface BumpOptions {
	/** If true, report actions but do not write. */
	dryRun?: boolean;
	/** Include any packages reserved for release builds. */
	includeReleaseOnlyPackages?: boolean;
	/**
	 * When true, only rewrite the `version` field. Does not touch dependency
	 * references or inject `optionalDependencies`. Safe to commit to git
	 * because it preserves `workspace:*` dep specs that the lockfile expects.
	 *
	 * When false (default), also rewrites `workspace:*` deps to the literal
	 * version and injects `optionalDependencies` on meta packages. This is
	 * the publish-time mode used by CI — never committed.
	 */
	versionOnly?: boolean;
	/** GitHub repository slug recorded in publish-time package metadata. */
	repository?: string;
	/**
	 * Selected target groups. When set, only in-scope package families are
	 * bumped, and dependencies on out-of-scope families are pinned to their
	 * latest already-published version instead of the (never-built) new
	 * version. Omit for a full run. Ignored in `versionOnly` mode.
	 */
	targets?: TargetGroup[];
	/**
	 * Branch preview run. Previews write the preview version to every package,
	 * including `INDEPENDENT_VERSION_PACKAGES`, so a preview never publishes
	 * their release version.
	 */
	preview?: boolean;
}

export function githubRepositoryUrl(repository: string): string {
	if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository)) {
		throw new Error(
			`invalid GitHub repository ${JSON.stringify(repository)}; expected owner/repo`,
		);
	}
	return `https://github.com/${repository}.git`;
}

function requirePublishRepository(repository: string | undefined): string {
	if (!repository) {
		throw new Error(
			"publish-time package metadata requires a GitHub repository",
		);
	}
	return repository;
}

/**
 * Rewrite every discovered package's `version` to the given string.
 *
 * In full mode (default, `versionOnly: false`): also injects
 * `optionalDependencies` on meta packages and rewrites `workspace:*`
 * dependency references to the literal version. This is the publish-time
 * mode used by CI and must NOT be committed — it breaks
 * `pnpm install --frozen-lockfile` because the lockfile expects
 * `workspace:*`, not literal versions.
 *
 * In version-only mode (`versionOnly: true`): only rewrites the `version`
 * field. Safe to commit. Used by `cut-release.ts` so the repo records the
 * new version in package.jsons without breaking the lockfile.
 *
 * Returns the number of files written.
 */
export async function bumpPackageJsons(
	repoRoot: string,
	version: string,
	opts: BumpOptions = {},
): Promise<number> {
	const families = opts.targets ? scopedFamilies(opts.targets) : undefined;
	const packages = discoverPackages(repoRoot, {
		includeReleaseOnly: opts.includeReleaseOnlyPackages,
		families,
	});
	const packageNames = new Set(packages.map((p) => p.name));
	const metaPlatformMap = buildMetaPlatformMap(packages);
	const versionOnly = opts.versionOnly ?? false;
	const catalog = await loadDefaultCatalog(repoRoot);
	const versionOf = new Map(
		packages.map((p) => [
			p.name,
			!opts.preview && INDEPENDENT_VERSION_PACKAGES.has(p.name)
				? (readPackageJson(p.dir)?.version ?? version)
				: version,
		]),
	);

	// Cache `npm view <pkg> version` lookups for out-of-scope dependencies so a
	// dep referenced by several packages is only resolved once.
	const latestCache = new Map<string, string>();
	const resolveLatestPublished = async (dep: string): Promise<string> => {
		const cached = latestCache.get(dep);
		if (cached) return cached;
		const { stdout } = await $`npm view ${dep} version`;
		const latest = stdout.trim();
		if (!latest) {
			throw new Error(
				`could not resolve latest published version for out-of-scope dependency ${dep}`,
			);
		}
		latestCache.set(dep, latest);
		return latest;
	};

	let updated = 0;
	for (const pkg of packages) {
		const pkgJsonPath = join(pkg.dir, "package.json");
		const raw = await fs.readFile(pkgJsonPath, "utf8");
		const pkgJson: PackageJson = JSON.parse(raw);

		pkgJson.version = versionOf.get(pkg.name) ?? version;

		if (!versionOnly) {
			// npm does not apply pnpm-specific publishConfig export overrides.
			if (pkgJson.publishConfig?.exports !== undefined) {
				pkgJson.exports = pkgJson.publishConfig.exports;
			}
			pkgJson.repository = {
				type: "git",
				url: githubRepositoryUrl(requirePublishRepository(opts.repository)),
				directory: pkg.relDir,
			};

			// Inject optionalDependencies on meta packages so end users get the
			// correct platform-specific binary via npm's os/cpu/libc resolution.
			const platformPkgs = metaPlatformMap.get(pkg.name);
			if (platformPkgs && platformPkgs.length > 0) {
				pkgJson.optionalDependencies = pkgJson.optionalDependencies ?? {};
				for (const platPkg of platformPkgs) {
					pkgJson.optionalDependencies[platPkg] = version;
				}
			}

			for (const field of DEP_FIELDS) {
				const deps = pkgJson[field];
				if (!deps) continue;
				for (const [dep, spec] of Object.entries(deps)) {
					// Resolve pnpm `catalog:` specs first. Catalog deps are often
					// third-party (e.g. drizzle-orm), so this must run before the
					// `workspace:`/our-package checks below skip external deps.
					if (typeof spec === "string" && spec.startsWith("catalog:")) {
						const resolved = resolveCatalogSpec(
							catalog,
							spec,
							dep,
							pkg.name,
						);
						deps[dep] = resolved;
						log.info(
							`resolved catalog dep ${pkg.name} -> ${dep}@${resolved}`,
						);
						continue;
					}
					const isWorkspace =
						typeof spec === "string" && spec.startsWith("workspace:");
					const isPinnedInternal =
						packageNames.has(dep) && semver.valid(spec) !== null;
					if (!isWorkspace && !isPinnedInternal) continue;
					const isOurPkg =
						packageNames.has(dep) ||
						dep.startsWith("@rivetkit/") ||
						dep === "rivetkit";
					if (!isOurPkg) continue;
					// A dependency on a family that is out of scope this run was
					// never rebuilt or republished at `version`. Pin it to the
					// latest already-published version so the package still
					// installs (e.g. a rivetkit-only preview keeps a working
					// reference to the last published @rivetkit/engine-cli).
					if (families && !families.has(packageFamily(dep))) {
						const latest = await resolveLatestPublished(dep);
						deps[dep] = latest;
						log.info(
							`pinning out-of-scope dep ${pkg.name} -> ${dep}@${latest}`,
						);
						continue;
					}
					// An independent package can stay published across many releases, so it
					// accepts any later release of the shared-version packages it uses.
					deps[dep] =
						!opts.preview &&
						INDEPENDENT_VERSION_PACKAGES.has(pkg.name) &&
						!INDEPENDENT_VERSION_PACKAGES.has(dep)
							? `^${version}`
							: (versionOf.get(dep) ?? version);
				}
			}

			// Fail loudly if a pnpm workspace protocol spec survived. These
			// never resolve on a registry, so shipping one produces an
			// uninstallable package (see the `catalog:` leak in rivetkit@2.3.14).
			for (const field of DEP_FIELDS) {
				const deps = pkgJson[field];
				if (!deps) continue;
				for (const [dep, spec] of Object.entries(deps)) {
					if (
						typeof spec === "string" &&
						(spec.startsWith("workspace:") ||
							spec.startsWith("catalog:"))
					) {
						const protocol = spec.slice(0, spec.indexOf(":"));
						throw new Error(
							`unresolved ${protocol}: spec in ${pkg.name} -> ${dep} ("${spec}"); it would publish an uninstallable package`,
						);
					}
				}
			}
		}

		// Tab-indented, trailing newline — matches the repo convention.
		const newContent = `${JSON.stringify(pkgJson, null, "\t")}\n`;
		if (opts.dryRun) {
			log.info(`[dry-run] would update ${pkg.name} -> ${version}`);
		} else {
			await fs.writeFile(pkgJsonPath, newContent);
			log.info(`updated ${pkg.name} -> ${version}`);
		}
		updated++;
	}

	log.info(`total: ${updated} package.json files updated to ${version}`);
	return updated;
}

export async function bumpCargoVersions(
	repoRoot: string,
	version: string,
	opts: Pick<BumpOptions, "dryRun"> = {},
): Promise<void> {
	const cargoTomlPath = join(repoRoot, "Cargo.toml");
	const cargoToml = await fs.readFile(cargoTomlPath, "utf8");
	let next = cargoToml.replace(
		/(\[workspace\.package\]\n(?:[^\n]*\n)*?[ \t]*version = )"[^"]+"/,
		`$1"${version}"`,
	);
	for (const dep of PUBLISHED_RUST_WORKSPACE_DEPS) {
		const escapedDep = dep.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
		const depTable = new RegExp(
			`(\\[workspace\\.dependencies\\.${escapedDep}\\]\\n(?:[^\\n]*\\n)*?[ \\t]*version = )"=[^"]+"`,
			"m",
		);
		next = next.replace(depTable, `$1"=${version}"`);
	}

	if (next === cargoToml) {
		log.info(`Cargo.toml Rust versions already set to ${version}`);
		return;
	}

	if (opts.dryRun) {
		log.info(`[dry-run] would update Cargo.toml Rust versions -> ${version}`);
	} else {
		await fs.writeFile(cargoTomlPath, next);
		log.info(`updated Cargo.toml Rust versions -> ${version}`);
	}
}

/**
 * Rewrite non-package.json source files to the given version. Called only by
 * the local release cutter — CI uses `bumpPackageJsons` which touches the
 * same packages via discovery.
 *
 * This deliberately does NOT include `rivetkit-typescript/packages/*` or other
 * package.json globs — those are owned by `bumpPackageJsons`. Including them
 * here would cause double-writes with different formatters.
 */
export async function updateSourceFiles(
	repoRoot: string,
	version: string,
	opts: Pick<BumpOptions, "dryRun"> = {},
): Promise<void> {
	// Serverless examples are disabled for v3; pnpm workspace exclusions own the list.
	const workspaceYaml = await fs
		.readFile(join(repoRoot, "pnpm-workspace.yaml"), "utf8")
		.catch(() => "");
	const disabledExampleGlobs = Array.from(
		workspaceYaml.matchAll(/^\s*-\s+'!(examples\/[^']+)'/gm),
		(match) => `${match[1]}/**`,
	);
	const findReplace: Array<{
		path: string;
		find: RegExp;
		replace: string;
		required?: boolean;
	}> = [
		{
			path: "Cargo.toml",
			find: /([ \t]*)\[workspace\.package\]\n\1version = ".*"/,
			replace: `$1[workspace.package]\n$1version = "${version}"`,
		},
		// Example dependency specs — examples pin rivetkit / @rivetkit/*.
		// Root package.json resolutions override these in development, but
		// released examples shipped to users should carry the new version.
		{
			path: "examples/**/package.json",
			find: /"(@rivetkit\/[^"]+|rivetkit)": "\^?[0-9]+\.[0-9]+\.[0-9]+(?:-[^"]+)?"/g,
			replace: `"$1": "^${version}"`,
			required: false,
		},
	];

	for (const { path: globPath, find, replace, required = true } of findReplace) {
		const paths = await glob(globPath, {
			cwd: repoRoot,
			ignore: ["**/node_modules/**", ...disabledExampleGlobs],
		});
		if (paths.length === 0) {
			if (required) {
				throw new Error(`no paths matched: ${globPath}`);
			}
			continue;
		}
		for (const fileRelPath of paths) {
			const filePath = resolvePath(repoRoot, fileRelPath);
			const file = await fs.readFile(filePath, "utf-8");

			find.lastIndex = 0;
			const hasMatch = find.test(file);
			if (!hasMatch) {
				if (required) {
					throw new Error(
						`file does not match ${find}: ${fileRelPath}`,
					);
				}
				continue;
			}

			find.lastIndex = 0;
			const newFile = file.replace(find, replace);
			if (opts.dryRun) {
				log.info(`[dry-run] would update ${fileRelPath}`);
			} else {
				await fs.writeFile(filePath, newFile);
				log.info(`updated ${fileRelPath}`);
			}
		}
	}
}

/** Keep pinned example dependencies installable before their new version reaches npm. */
export async function bumpExampleLockfile(
	repoRoot: string,
	version: string,
	opts: Pick<BumpOptions, "dryRun"> = {},
): Promise<void> {
	const lockPath = join(repoRoot, "pnpm-lock.yaml");
	let lockfile = await fs.readFile(lockPath, "utf8");
	const packageDirs = new Map(
		discoverPackages(repoRoot, { includeReleaseOnly: true }).map((pkg) => [pkg.name, pkg.dir]),
	);
	const rootManifest = JSON.parse(await fs.readFile(join(repoRoot, "package.json"), "utf8").catch(() => "{}"));
	const overrides: Record<string, string> = rootManifest.pnpm?.overrides ?? {};
	const workspaceYaml = await fs.readFile(join(repoRoot, "pnpm-workspace.yaml"), "utf8");
	const disabledExampleGlobs = Array.from(
		workspaceYaml.matchAll(/^\s*-\s+'!(examples\/[^']+)'/gm),
		(match) => `${match[1]}/**`,
	);
	const activeExamples = new Set(await glob("examples/**/package.json", {
		cwd: repoRoot,
		ignore: ["**/node_modules/**", ...disabledExampleGlobs],
	}));
	const importers = [...lockfile.matchAll(/^  (examples\/[^:\n]+):\n/gm)];
	let changed = 0;
	for (const importer of importers.reverse()) {
		const importerPath = importer[1];
		if (!activeExamples.has(`${importerPath}/package.json`)) continue;
		const importerDir = join(repoRoot, importerPath);
		const manifest = readPackageJson(importerDir) as PackageJson | null;
		if (!manifest) continue;
		const start = importer.index;
		const next = /^  [^ \n].*:\n/gm;
		next.lastIndex = start + importer[0].length;
		const end = next.exec(lockfile)?.index ?? lockfile.length;
		let section = lockfile.slice(start, end);
		for (const field of DEP_FIELDS) {
			for (const [name, specifier] of Object.entries(manifest[field] ?? {})) {
				if (!/^(?:@rivetkit\/|rivetkit$)/.test(name) ||
					!/^\^?\d+\.\d+\.\d+(?:-[^\s]+)?$/.test(specifier)) continue;
				if (overrides[name]) continue;
				const packageDir = packageDirs.get(name);
				if (!packageDir) throw new Error(`no publish package found for ${name}`);
				const yamlName = name.startsWith("@") ? `'${name}'` : name;
				const entry = new RegExp(
					`(^      ${yamlName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}:\\n)        specifier: [^\\n]+\\n        version: [^\\n]+`,
					"m",
				);
				if (!entry.test(section)) {
					throw new Error(`missing ${name} lockfile entry in ${importerPath}`);
				}
				const link = relative(importerDir, packageDir).replaceAll("\\", "/");
				section = section.replace(entry,
					`$1        specifier: ^${version}\n        version: link:${link}`);
				changed++;
			}
		}
		lockfile = lockfile.slice(0, start) + section + lockfile.slice(end);
	}
	if (opts.dryRun) log.info(`[dry-run] would update ${changed} example lockfile entries`);
	else {
		await fs.writeFile(lockPath, lockfile);
		log.info(`updated ${changed} example lockfile entries`);
	}
}

// -----------------------------------------------------------------------------
// Local semver helpers — used only by `cut-release.ts`.
// -----------------------------------------------------------------------------

/** Release tags live on the OSS repository, so read them from there instead of a local clone. */
async function getAllGitVersions(): Promise<string[]> {
	let stdout: string;
	try {
		({ stdout } = await $`git ls-remote --tags --refs https://github.com/${OSS_REPOSITORY}.git refs/tags/v*`);
	} catch {
		throw new Error(
			"could not list OSS release tags — refusing to compute the latest flag without them",
		);
	}
	const tags = stdout
		.trim()
		.split("\n")
		.filter(Boolean)
		.map((line) => line.split("refs/tags/")[1] ?? "");
	if (tags.length === 0) return [];
	return tags
		.map((tag) => tag.replace(/^v/, ""))
		.filter((v) => semver.valid(v))
		.sort((a, b) => semver.rcompare(a, b));
}

export async function getLatestGitVersion(): Promise<string | null> {
	const versions = await getAllGitVersions();
	const stable = versions.filter((v) => {
		const p = semver.parse(v);
		return p && p.prerelease.length === 0;
	});
	return stable[0] ?? null;
}

export async function listRecentVersions(limit = 10): Promise<string[]> {
	const all = await getAllGitVersions();
	return all.slice(0, limit);
}

/**
 * Auto-detect whether a version should be tagged as `latest`. A version is
 * `latest` only if it has no prerelease identifier AND is greater than any
 * existing stable git tag.
 */
export async function shouldTagAsLatest(version: string): Promise<boolean> {
	const parsed = semver.parse(version);
	if (!parsed) throw new Error(`invalid semantic version: ${version}`);
	if (parsed.prerelease.length > 0) return false;
	const latest = await getLatestGitVersion();
	if (!latest) return true;
	return semver.gt(version, latest);
}

/**
 * CLI-only release versions (`X.Y.Z-cli.N`). They publish only `@rivetkit/cli`
 * and its platform packages, so unlike other prereleases they may take the npm
 * `latest` dist-tag.
 */
export function isCliReleaseVersion(version: string): boolean {
	return /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-cli\.(0|[1-9]\d*)$/.test(version);
}

/** Prereleases can have versioned artifacts, but must never move latest. */
export function releaseLatest(version: string, requested: boolean): boolean {
	const parsed = semver.parse(version);
	if (!parsed) throw new Error(`invalid semantic version: ${version}`);
	return requested && parsed.prerelease.length === 0;
}

export interface ResolveVersionOpts {
	version?: string;
	major?: boolean;
	minor?: boolean;
	patch?: boolean;
}

export async function resolveVersion(
	opts: ResolveVersionOpts,
): Promise<string> {
	if (opts.version) {
		if (!semver.valid(opts.version)) {
			throw new Error(`invalid semantic version: ${opts.version}`);
		}
		return opts.version;
	}
	if (!opts.major && !opts.minor && !opts.patch) {
		throw new Error("must provide --version, --major, --minor, or --patch");
	}
	const latest = await getLatestGitVersion();
	if (!latest) {
		throw new Error(
			"no existing version tags found — use --version to set an explicit version",
		);
	}
	let next: string | null = null;
	if (opts.major) next = semver.inc(latest, "major");
	else if (opts.minor) next = semver.inc(latest, "minor");
	else if (opts.patch) next = semver.inc(latest, "patch");
	if (!next) throw new Error("failed to compute next version");
	return next;
}
