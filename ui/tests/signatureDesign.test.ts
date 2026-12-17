// Run with `npm run test:ui` (Node's own test runner; Node strips the types).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  blankDesign,
  buildSignatureHtml,
  parseDesign,
  safeUrl,
  type SignatureDesign,
} from "../src/lib/signatureDesign.ts";

const LOGO = "data:image/png;base64,iVBORw0KGgo=";

function full(over: Partial<SignatureDesign> = {}): SignatureDesign {
  return {
    ...blankDesign("Alex Example", "alex@example.com"),
    signOff: "Kind regards,",
    jobTitle: "Director",
    company: "Example Studio Ltd",
    phone: "01632 960000",
    website: "example.com",
    links: [{ label: "Portfolio", url: "https://example.org/alex" }],
    disclaimer: "Sample Company Ltd, registered in England 00000000.",
    logo: { dataUri: LOGO, width: 64 },
    ...over,
  };
}

/** Name-only design: everything else blank. */
function bare(over: Partial<SignatureDesign> = {}): SignatureDesign {
  return { ...blankDesign(), name: "Alex Example", ...over };
}

test("blank design defaults", () => {
  const d = blankDesign("Alex Example", "alex@example.com");
  assert.equal(d.v, 1);
  assert.equal(d.layout, "accentBar");
  assert.equal(d.accent, "#22D3C4");
  assert.equal(d.font, "Arial");
  assert.equal(d.fontSize, 13);
  assert.equal(d.spacing, "normal");
  assert.equal(d.nameStyle, "bold");
  assert.equal(d.separator, "dot");
  assert.equal(d.name, "Alex Example");
  assert.equal(d.email, "alex@example.com");
  assert.equal(d.logo, null);
});

test("accent bar layout has the coloured bar and the logo after the text", () => {
  const html = buildSignatureHtml(full());
  assert.match(html, /border-left:3px solid #22D3C4;padding-left:12px;/);
  assert.ok(html.indexOf("Alex Example") < html.indexOf("<img"), html);
});

test("logo left layout puts the logo cell before the text", () => {
  const html = buildSignatureHtml(full({ layout: "logoLeft" }));
  assert.ok(html.indexOf("<img") < html.indexOf("Alex Example"), html);
  assert.match(html, /vertical-align:top;padding-right:14px;/);
});

test("stacked layout puts the logo above the text", () => {
  const html = buildSignatureHtml(full({ layout: "stacked" }));
  assert.ok(html.indexOf("<img") < html.indexOf("Alex Example"), html);
  assert.match(html, /display:block;border:0;margin-bottom:8px;/);
});

test("minimal layout is one line with no logo", () => {
  const html = buildSignatureHtml(full({ layout: "minimal" }));
  assert.doesNotMatch(html, /<img/);
  assert.doesNotMatch(html, /<div/);
  assert.match(html, /Director, Example Studio Ltd/);
});

test("base style carries font, size, spacing and text colour", () => {
  const html = buildSignatureHtml(full({ font: "Georgia", fontSize: 15, spacing: "roomy", textColour: "#555555" }));
  assert.match(html, /font-family:Georgia,Helvetica,sans-serif;font-size:15px;line-height:1.8;color:#555555;/);
});

test("sign-off before the table and disclaimer after it", () => {
  const html = buildSignatureHtml(full());
  assert.ok(html.startsWith("<p"), html);
  assert.ok(html.indexOf("Kind regards,") < html.indexOf("<table"));
  assert.ok(html.indexOf("registered in England") > html.indexOf("</table>"));
  assert.match(html, /font-size:11px;line-height:1.5;color:#8a8a8a;margin:12px 0 0 0;/);
});

test("name-only design has one line and no stray separators", () => {
  for (const layout of ["stacked", "logoLeft", "accentBar"] as const) {
    const html = buildSignatureHtml(bare({ layout }));
    assert.equal(html.match(/<div/g)?.length, 1, `${layout}: ${html}`);
    assert.doesNotMatch(html, /·|\||, </, `${layout}: ${html}`);
    assert.doesNotMatch(html, /<p/, `${layout}: ${html}`);
  }
  const min = buildSignatureHtml(bare({ layout: "minimal" }));
  assert.doesNotMatch(min, /·|\|/, min);
});

test("company without a job title has no leading comma", () => {
  const html = buildSignatureHtml(bare({ company: "Example Studio Ltd" }));
  assert.match(html, /<div>Example Studio Ltd<\/div>/);
});

test("field text is escaped and Welsh letters kept", () => {
  const html = buildSignatureHtml(bare({ name: `<script>x</script> & "Ŵyn ŷ"` }));
  assert.match(html, /&lt;script&gt;x&lt;\/script&gt; &amp; &quot;Ŵyn ŷ&quot;/);
  assert.doesNotMatch(html, /<script/);
});

test("safe links only", () => {
  assert.equal(safeUrl("javascript:alert(1)"), null);
  assert.equal(safeUrl(" JavaScript:alert(1)"), null);
  assert.equal(safeUrl("data:text/html,x"), null);
  assert.equal(safeUrl("www.example.com"), "https://www.example.com");
  assert.equal(safeUrl("example.com/about"), "https://example.com/about");
  assert.equal(safeUrl("https://example.com"), "https://example.com");
  assert.equal(safeUrl("http://example.com"), "http://example.com");
  assert.equal(safeUrl("mailto:alex@example.com"), "mailto:alex@example.com");
  assert.equal(safeUrl(""), null);
  assert.equal(safeUrl("not a url"), null);
});

test("an unsafe link shows as text, not a link", () => {
  const html = buildSignatureHtml(bare({ links: [{ label: "Bad", url: "javascript:alert(1)" }] }));
  assert.doesNotMatch(html, /javascript/);
  assert.match(html, /Bad/);
});

test("contact details become links", () => {
  const html = buildSignatureHtml(full());
  assert.match(html, /href="tel:01632960000"/);
  assert.match(html, /href="mailto:alex@example.com"/);
  assert.match(html, /href="https:\/\/example.com"/);
  assert.match(html, /color:#22D3C4;text-decoration:none;/);
});

test("separators", () => {
  assert.match(buildSignatureHtml(full({ separator: "bar" })), /<span style="color:#aaaaaa"> \| <\/span>/);
  assert.match(buildSignatureHtml(full({ separator: "dot" })), /<span style="color:#aaaaaa"> · <\/span>/);
  const lines = buildSignatureHtml(full({ separator: "lines" }));
  assert.match(lines, /01632 960000<\/a><br><a href="mailto/);
});

test("name styles", () => {
  assert.match(buildSignatureHtml(bare({ nameStyle: "boldAccent" })), /font-weight:bold;color:#22D3C4;/);
  assert.match(buildSignatureHtml(bare({ nameStyle: "large", fontSize: 13 })), /font-weight:bold;font-size:17px;/);
});

test("output is email-safe: tables and inline styles only", () => {
  for (const layout of ["stacked", "logoLeft", "accentBar", "minimal"] as const) {
    const html = buildSignatureHtml(full({ layout }));
    assert.doesNotMatch(html, /class=|<style|display:flex|grid/, layout);
    assert.match(html, /<table cellpadding="0" cellspacing="0" border="0"/, layout);
  }
});

test("logo keeps its size and an alt text", () => {
  const html = buildSignatureHtml(full({ logo: { dataUri: LOGO, width: 88 } }));
  assert.match(html, /<img src="data:image\/png;base64,iVBORw0KGgo=" width="88" alt="Example Studio Ltd"/);
});

test("a logo that isn't an embedded picture is left out", () => {
  const html = buildSignatureHtml(full({ logo: { dataUri: "https://example.com/logo.png", width: 64 } }));
  assert.doesNotMatch(html, /<img/);
});

test("parseDesign", () => {
  assert.equal(parseDesign(null), null);
  assert.equal(parseDesign("{bad"), null);
  assert.equal(parseDesign('{"v":2}'), null);
  const d = full();
  assert.deepEqual(parseDesign(JSON.stringify(d)), d);
  // Missing fields from an older save are filled from the defaults.
  const partial = parseDesign('{"v":1,"name":"Alex Example","layout":"minimal"}');
  assert.equal(partial?.layout, "minimal");
  assert.equal(partial?.font, "Arial");
  assert.deepEqual(partial?.links, []);
});

// A design comes back from the database and from other devices through sync, so nothing in
// it is trusted: wrong types and odd values are replaced with defaults.
test("parseDesign repairs a malformed design", () => {
  const d = parseDesign(
    JSON.stringify({
      v: 1,
      name: 5,
      links: null,
      accent: '"><script>',
      layout: "sideways",
      font: "Comic Sans",
      fontSize: 40,
      logo: { dataUri: "data:image/png;base64,iVBORw0KGgo=", width: '64" onload="x' },
    }),
  )!;
  assert.equal(d.name, "");
  assert.deepEqual(d.links, []);
  assert.equal(d.accent, "#22D3C4");
  assert.equal(d.layout, "accentBar");
  assert.equal(d.font, "Arial");
  assert.equal(d.fontSize, 13);
  assert.equal(d.logo?.width, 64);
  assert.equal(parseDesign('{"v":1,"logo":{"width":64}}')?.logo, null);
  assert.deepEqual(parseDesign('{"v":1,"links":[{"label":"A","url":"https://example.org"},7,{"label":1}]}')?.links, [
    { label: "A", url: "https://example.org" },
  ]);
});

test("a bad logo width never reaches the HTML", () => {
  const html = buildSignatureHtml(full({ logo: { dataUri: LOGO, width: '64" onload="x' as never } }));
  assert.match(html, /width="64"/);
  assert.doesNotMatch(html, /onload/);
});
