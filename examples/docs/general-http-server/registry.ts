import { actor, setup } from "rivetkit";

const counter = actor({ actions: {} });

export const registry = setup({ use: { counter } });
