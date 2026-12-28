import { Core, type ClientOptions } from './core.ts';
import { resources } from './operations.ts';

export { KofraError, type Problem, type ClientOptions, type CallOptions } from './core.ts';
export type { Plan } from './operations.ts';
export type { components, operations, paths } from './schema.ts';

/**
 * `const kofra = new Kofra({ token })`, then `await kofra.buckets.list()`.
 * `implements` stops the build when a generated resource is missing here.
 */
export class Kofra implements ReturnType<typeof resources> {
	readonly core: Core;
	readonly account;
	readonly buckets;
	readonly keys;
	readonly usage;
	readonly events;
	readonly objects;
	readonly tokens;
	readonly audit;

	constructor(options: ClientOptions = {}) {
		this.core = new Core(options);
		const r = resources(this.core);
		this.account = r.account;
		this.buckets = r.buckets;
		this.keys = r.keys;
		this.usage = r.usage;
		this.events = r.events;
		this.objects = r.objects;
		this.tokens = r.tokens;
		this.audit = r.audit;
	}
}

interface Page<T> {
	data: T[];
	next_cursor: string | null;
}

/**
 * Every item of a cursor-paged list:
 * `for await (const b of paginate((a) => kofra.buckets.list(a))) ...`.
 * Stops at the end of the list, or at an empty page that hands back the
 * cursor it was fetched with (the event feed has caught up: it always returns
 * a cursor to poll from). An empty page with a new cursor is read past: a list
 * can hold a page with no `data` (a page of only folder `prefixes`, or of
 * buckets a token cannot see). Only `data` is yielded.
 */
export async function* paginate<T, A extends { cursor?: string }>(
	list: (args: A) => Promise<Page<T>>,
	args: A = {} as A
): AsyncGenerator<T> {
	let cursor = args.cursor;
	for (;;) {
		const page = await list({ ...args, cursor });
		if (page.data.length > 0 && cursor !== undefined && page.next_cursor === cursor)
			throw new Error(
				'Kofra: the list returned the same cursor again; stopping instead of looping.'
			);
		yield* page.data;
		if (!page.next_cursor || (page.data.length === 0 && page.next_cursor === cursor)) return;
		cursor = page.next_cursor;
	}
}
