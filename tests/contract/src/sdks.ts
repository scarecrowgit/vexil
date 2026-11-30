// The three pinned SDK versions, installed side by side through npm aliases.
import { createFlagsmithInstance as create122 } from 'sdk122/isomorphic';
import { createFlagsmithInstance as create123 } from 'sdk123/isomorphic';
import { createFlagsmithInstance as create124 } from 'sdk124/isomorphic';
import * as react122 from 'sdk122/react';
import * as react123 from 'sdk123/react';
import * as react124 from 'sdk124/react';

export interface Sdk {
  version: string;
  create: () => any;
  react: { FlagsmithProvider: any; useFlags: any };
}

export const SDKS: Sdk[] = [
  { version: '12.2.0', create: create122 as () => any, react: react122 as any },
  { version: '12.3.0', create: create123 as () => any, react: react123 as any },
  { version: '12.4.0', create: create124 as () => any, react: react124 as any },
];
