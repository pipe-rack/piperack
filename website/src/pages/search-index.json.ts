import { docs, pathFor } from '../docs';

export function GET() {
  return Response.json(docs.map(({ title, slug, source }) => ({ title, url: pathFor(slug), source })));
}
