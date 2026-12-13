// Number formatting shared by the panel.

/**
 * 12345 reads "12,345".
 * @param {number} n
 * @returns {string}
 */
function int(n) {
    return String(Math.floor(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

/**
 * 0.4 reads "$0.40".
 * @param {number} n
 * @returns {string}
 */
function usd(n) {
    return `$${n.toFixed(2)}`;
}

module.exports = { int, usd };
