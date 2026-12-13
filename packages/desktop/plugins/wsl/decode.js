// A small JSON decoder, for settings earlier versions saved as JSON text. Null for text that
// isn't JSON.

function decode(text) {
    if (typeof text !== "string") {
        return null;
    }
    try {
        return JSON.parse(text);
    } catch {
        return null;
    }
}

module.exports = decode;
