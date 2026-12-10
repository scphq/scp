import { serve } from "./serve";

const { url } = await serve(Number(process.env.PORT ?? 5180));
console.log(`objectives on the mock source: ${url}/inbox  (add ?issues=10000 for scale, ?live for presence ticks)`);
