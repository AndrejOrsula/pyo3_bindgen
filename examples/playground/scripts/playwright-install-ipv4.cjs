'use strict';

const dns = require('node:dns');

const lookup = dns.promises.lookup;
dns.promises.lookup = function (...args) {
  const options = args[1];
  if (options && options.family === 6 && options.all === true) {
    return Promise.resolve([]);
  }
  return lookup.apply(this, args);
};
