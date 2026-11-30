// `npm run seed` — seed the fixture into a running Vexil and print the keys (manual testing).
import { seed } from './seed.ts';
const f = await seed(process.argv[2]);
console.log(JSON.stringify(f, null, 2));
