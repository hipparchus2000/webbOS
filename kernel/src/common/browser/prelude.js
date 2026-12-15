// LenaOS browser prelude: the "don't-care list" APIs,
// implemented in-tree in JS on top of the engine's existing
// primitives. Evaluated once per JS context.
//
// Honest remainders (also in docs/BROWSER-COMPLIANCE.md):
//  - WeakMap/WeakSet hold strong references (no ephemeron GC
//    in this engine); semantics otherwise follow the spec.
//  - Atomics is single-threaded: operations are plain
//    read-modify-write, wait() throws on the main thread as
//    the spec requires, notify() wakes nobody (returns 0).
//  - Intl covers en-GB/en-US formatting properly and other
//    locales approximately (grouping/decimal separators for
//    common locales, English month/weekday names).
//  - Temporal: ISO calendar, UTC and fixed-offset zones.
//    Named IANA zones other than UTC throw RangeError rather
//    than silently computing wrong offsets. No BigInt in
//    this engine, so epochNanoseconds is a Number.
//  - IndexedDB persists to localStorage (JSON values);
//    structured-clone types beyond JSON (Blob, Date, Map...)
//    are stored by their JSON form. In-memory fallback.
//  - Workers run on the same thread in a closure scope:
//    message passing and lifecycle are real, isolation and
//    parallelism are not. Blob/data: URLs only.
//  - Service workers: registration lifecycle is real, but
//    the worker script is not executed and fetches are not
//    intercepted (controller stays null).
//  - WebRTC: same-page loopback signalling + data channels.
//    No network, no media tracks (getUserMedia absent).
//  - XR: presence detection only; no headset, sessions
//    reject with NotSupportedError.
//  - WebAssembly: core spec interpreter (see wasm.rs); no
//    SIMD/threads/GC. Exported memory buffer is a copy.
//  - Shadow DOM content is not rendered and slots do not
//    distribute (native side, js.rs).
(function () {
'use strict';
var G = globalThis;
function def(name, value) {
  if (typeof G[name] === 'undefined') G[name] = value;
}
function isObj(v) {
  return (typeof v === 'object' && v !== null) ||
         typeof v === 'function';
}

// ---------------- WeakMap / WeakSet ----------------
function WeakMap(iterable) {
  if (!(this instanceof WeakMap)) {
    throw new TypeError("Constructor WeakMap requires 'new'");
  }
  this._entries = [];
  if (iterable != null) {
    var self = this;
    iterable.forEach(function (pair) { self.set(pair[0], pair[1]); });
  }
}
WeakMap.prototype.set = function (key, value) {
  if (!isObj(key)) throw new TypeError('Invalid value used as weak map key');
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === key) {
      this._entries[i][1] = value;
      return this;
    }
  }
  this._entries.push([key, value]);
  return this;
};
WeakMap.prototype.get = function (key) {
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === key) return this._entries[i][1];
  }
  return undefined;
};
WeakMap.prototype.has = function (key) {
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === key) return true;
  }
  return false;
};
WeakMap.prototype.delete = function (key) {
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === key) {
      this._entries.splice(i, 1);
      return true;
    }
  }
  return false;
};
function WeakSet(iterable) {
  if (!(this instanceof WeakSet)) {
    throw new TypeError("Constructor WeakSet requires 'new'");
  }
  this._items = [];
  if (iterable != null) {
    var self = this;
    iterable.forEach(function (v) { self.add(v); });
  }
}
WeakSet.prototype.add = function (value) {
  if (!isObj(value)) throw new TypeError('Invalid value used in weak set');
  if (!this.has(value)) this._items.push(value);
  return this;
};
WeakSet.prototype.has = function (value) {
  return this._items.indexOf(value) !== -1;
};
WeakSet.prototype.delete = function (value) {
  var i = this._items.indexOf(value);
  if (i === -1) return false;
  this._items.splice(i, 1);
  return true;
};
def('WeakMap', WeakMap);
def('WeakSet', WeakSet);

// ---------------- SharedArrayBuffer / Atomics ----------------
function SharedArrayBuffer(length) {
  // Single-threaded engine: a plain ArrayBuffer with the
  // right prototype chain. Atomics works on views of it.
  var buf = new ArrayBuffer(length);
  Object.setPrototypeOf(buf, SharedArrayBuffer.prototype);
  return buf;
}
SharedArrayBuffer.prototype = Object.create(ArrayBuffer.prototype);
Object.defineProperty(SharedArrayBuffer.prototype, 'byteLength', {
  get: function () { return this.byteLength; }
});
def('SharedArrayBuffer', SharedArrayBuffer);

function atomicCheck(ta, index) {
  if (!ta || typeof ta.length !== 'number' ||
      typeof ta.BYTES_PER_ELEMENT !== 'number') {
    throw new TypeError('Atomics: not an integer typed array');
  }
  var i = index | 0;
  if (i < 0 || i >= ta.length) {
    throw new RangeError('Atomics: index out of bounds');
  }
  return i;
}
var Atomics = {
  load: function (ta, index) { return ta[atomicCheck(ta, index)]; },
  store: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    ta[i] = value;
    return ta[i];
  },
  add: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = old + value; return old;
  },
  sub: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = old - value; return old;
  },
  and: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = old & value; return old;
  },
  or: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = old | value; return old;
  },
  xor: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = old ^ value; return old;
  },
  exchange: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    var old = ta[i]; ta[i] = value; return old;
  },
  compareExchange: function (ta, index, expected, replacement) {
    var i = atomicCheck(ta, index);
    var old = ta[i];
    if (old === expected) ta[i] = replacement;
    return old;
  },
  isLockFree: function (size) {
    return size === 1 || size === 2 || size === 4 || size === 8;
  },
  notify: function () { return 0; },
  wait: function () {
    throw new TypeError(
      'Atomics.wait cannot be called on the main thread');
  },
  waitAsync: function (ta, index, value) {
    var i = atomicCheck(ta, index);
    if (ta[i] !== value) {
      return { async: false, value: 'not-equal' };
    }
    return { async: true,
             value: new Promise(function () {}) };
  },
  pause: function () {}
};
def('Atomics', Atomics);

// ---------------- Intl ----------------
var LOCALE_SEP = {
  'en': [',', '.'], 'en-GB': [',', '.'], 'en-US': [',', '.'],
  'de': ['.', ','], 'de-DE': ['.', ','],
  'fr': [' ', ','], 'fr-FR': [' ', ','],
  'es': ['.', ','], 'it': ['.', ','], 'nl': ['.', ','],
  'sv': [' ', ','], 'pl': [' ', ','], 'ru': [' ', ','],
  'ja': [',', '.'], 'zh': [',', '.'], 'ko': [',', '.'],
  'pt': ['.', ','], 'hi': [',', '.']
};
var CURRENCY = {
  GBP: '£', USD: '$', EUR: '€', JPY: '¥', CNY: '¥',
  AUD: 'A$', CAD: 'C$', CHF: 'CHF ', SEK: 'kr ',
  NOK: 'kr ', DKK: 'kr ', PLN: 'zł ', INR: '₹', KRW: '₩'
};
function localeOf(locales) {
  if (!locales) return 'en-GB';
  if (Array.isArray(locales)) locales = locales[0];
  return String(locales || 'en-GB');
}
function sepFor(locale) {
  return LOCALE_SEP[locale] ||
         LOCALE_SEP[locale.split('-')[0]] || [',', '.'];
}
function groupInt(intPart, sep) {
  var neg = intPart.charAt(0) === '-';
  if (neg) intPart = intPart.slice(1);
  var out = '';
  while (intPart.length > 3) {
    out = sep + intPart.slice(-3) + out;
    intPart = intPart.slice(0, -3);
  }
  return (neg ? '-' : '') + intPart + out;
}
function formatNumber(value, locale, opts) {
  opts = opts || {};
  var sep = sepFor(locale);
  var style = opts.style || 'decimal';
  var minFrac = opts.minimumFractionDigits;
  var maxFrac = opts.maximumFractionDigits;
  if (style === 'currency') {
    if (minFrac === undefined) minFrac = 2;
    if (maxFrac === undefined) maxFrac = 2;
  } else if (style === 'percent') {
    value = value * 100;
    if (minFrac === undefined) minFrac = 0;
    if (maxFrac === undefined) maxFrac = 0;
  } else {
    if (minFrac === undefined) minFrac = 0;
    if (maxFrac === undefined) maxFrac = 3;
  }
  var minInt = opts.minimumIntegerDigits || 1;
  var notation = opts.notation || 'standard';
  var suffix = '';
  if (notation === 'compact') {
    var abs = Math.abs(value);
    if (abs >= 1e9) { value /= 1e9; suffix = 'B'; }
    else if (abs >= 1e6) { value /= 1e6; suffix = 'M'; }
    else if (abs >= 1e3) { value /= 1e3; suffix = 'K'; }
    if (opts.maximumFractionDigits === undefined) maxFrac = 1;
  }
  if (!isFinite(value)) {
    return (value < 0 ? '-' : '') + '∞';
  }
  var fixed = Math.abs(value).toFixed(maxFrac);
  // Trim trailing zeros down to minFrac.
  if (maxFrac > minFrac && fixed.indexOf('.') !== -1) {
    var parts = fixed.split('.');
    var frac = parts[1];
    while (frac.length > minFrac &&
           frac.charAt(frac.length - 1) === '0') {
      frac = frac.slice(0, -1);
    }
    fixed = frac ? parts[0] + '.' + frac : parts[0];
  }
  var dot = fixed.indexOf('.');
  var intPart = dot === -1 ? fixed : fixed.slice(0, dot);
  var fracPart = dot === -1 ? '' : fixed.slice(dot + 1);
  while (intPart.length < minInt) intPart = '0' + intPart;
  if (opts.useGrouping !== false) intPart = groupInt(intPart, sep[0]);
  var out = intPart + (fracPart ? sep[1] + fracPart : '');
  if (value < 0 || (value === 0 && 1 / value < 0)) out = '-' + out;
  out += suffix;
  if (style === 'percent') out += '%';
  if (style === 'currency') {
    var sym = CURRENCY[opts.currency] || (opts.currency + ' ');
    if (out.charAt(0) === '-') out = '-' + sym + out.slice(1);
    else out = sym + out;
  }
  if (style === 'unit' && opts.unit) out += ' ' + opts.unit;
  return out;
}
function NumberFormat(locales, options) {
  if (!(this instanceof NumberFormat)) {
    return new NumberFormat(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
  var self = this;
  this.format = function (v) {
    return formatNumber(Number(v), self._locale, self._options);
  };
}
NumberFormat.prototype.formatToParts = function (v) {
  return [{ type: 'literal', value: this.format(v) }];
};
NumberFormat.prototype.resolvedOptions = function () {
  var o = { locale: this._locale, numberingSystem: 'latn',
            style: this._options.style || 'decimal',
            useGrouping: this._options.useGrouping !== false };
  if (this._options.currency) o.currency = this._options.currency;
  return o;
};
NumberFormat.supportedLocalesOf = function (locales) {
  return Array.isArray(locales) ? locales.slice() : [locales];
};

var MONTHS = ['January', 'February', 'March', 'April', 'May',
  'June', 'July', 'August', 'September', 'October',
  'November', 'December'];
var MONTHS_SHORT = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
  'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
var DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday',
  'Thursday', 'Friday', 'Saturday'];
var DAYS_SHORT = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
function pad2(n) { return (n < 10 ? '0' : '') + n; }
function formatDate(date, locale, opts) {
  opts = opts || {};
  var d = (date instanceof Date) ? date : new Date(date);
  if (isNaN(d.getTime())) throw new RangeError('Invalid time value');
  var useUTC = opts.timeZone === 'UTC' || opts.timeZone === 'Etc/UTC';
  var get = function (name) {
    return useUTC ? d['getUTC' + name]() : d['get' + name]();
  };
  var year = get('FullYear'), month = get('Month'),
      day = get('Date'), dow = get('Day');
  var hour = get('Hours'), minute = get('Minutes'),
      second = get('Seconds');
  var anyField = opts.year || opts.month || opts.day ||
    opts.weekday || opts.hour || opts.minute || opts.second ||
    opts.dateStyle || opts.timeStyle;
  if (!anyField) {
    opts = { year: 'numeric', month: 'numeric', day: 'numeric' };
  }
  var parts = [];
  var dateStyle = opts.dateStyle;
  var timeStyle = opts.timeStyle;
  if (dateStyle) {
    if (dateStyle === 'full') {
      parts.push(DAYS[dow] + ', ' + day + ' ' + MONTHS[month] +
                 ' ' + year);
    } else if (dateStyle === 'long') {
      parts.push(day + ' ' + MONTHS[month] + ' ' + year);
    } else if (dateStyle === 'medium') {
      parts.push(day + ' ' + MONTHS_SHORT[month] + ' ' + year);
    } else {
      parts.push(pad2(day) + '/' + pad2(month + 1) + '/' + year);
    }
  } else {
    var dateParts = [];
    if (opts.weekday) {
      dateParts.push(opts.weekday === 'long' ? DAYS[dow]
        : opts.weekday === 'narrow' ? DAYS[dow].charAt(0)
        : DAYS_SHORT[dow]);
    }
    var usOrder = locale === 'en-US';
    var dayStr = opts.day === '2-digit' ? pad2(day) : String(day);
    var monthStr = null;
    if (opts.month === 'long') monthStr = MONTHS[month];
    else if (opts.month === 'short') monthStr = MONTHS_SHORT[month];
    else if (opts.month === 'narrow') monthStr = MONTHS[month].charAt(0);
    else if (opts.month === '2-digit') monthStr = pad2(month + 1);
    else if (opts.month) monthStr = String(month + 1);
    var yearStr = opts.year === '2-digit'
      ? pad2(year % 100) : String(year);
    if (opts.day && monthStr !== null && opts.year) {
      if (opts.month === 'long' || opts.month === 'short') {
        dateParts.push(usOrder
          ? monthStr + ' ' + dayStr + ', ' + yearStr
          : dayStr + ' ' + monthStr + ' ' + yearStr);
      } else {
        dateParts.push(usOrder
          ? monthStr + '/' + dayStr + '/' + yearStr
          : dayStr + '/' + monthStr + '/' + yearStr);
      }
    } else {
      if (opts.day) dateParts.push(dayStr);
      if (monthStr !== null) dateParts.push(monthStr);
      if (opts.year) dateParts.push(yearStr);
    }
    if (dateParts.length) parts.push(dateParts.join(' '));
  }
  var wantTime = timeStyle || opts.hour || opts.minute ||
                 opts.second;
  if (wantTime) {
    var hour12 = opts.hour12;
    if (hour12 === undefined) hour12 = locale === 'en-US';
    var h = hour, ampm = '';
    if (hour12) {
      ampm = hour < 12 ? ' AM' : ' PM';
      h = hour % 12;
      if (h === 0) h = 12;
    }
    var hStr = (opts.hour === '2-digit' || timeStyle)
      ? pad2(h) : String(h);
    var t = hStr + ':' + pad2(minute);
    if (opts.second || timeStyle === 'medium' ||
        timeStyle === 'long' || timeStyle === 'full') {
      t += ':' + pad2(second);
    }
    parts.push(t + ampm);
  }
  return parts.join(', ');
}
function DateTimeFormat(locales, options) {
  if (!(this instanceof DateTimeFormat)) {
    return new DateTimeFormat(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
  var self = this;
  this.format = function (date) {
    return formatDate(date === undefined ? new Date() : date,
                      self._locale, self._options);
  };
}
DateTimeFormat.prototype.formatToParts = function (date) {
  return [{ type: 'literal', value: this.format(date) }];
};
DateTimeFormat.prototype.resolvedOptions = function () {
  return { locale: this._locale, calendar: 'gregory',
           numberingSystem: 'latn',
           timeZone: this._options.timeZone || 'UTC' };
};
DateTimeFormat.supportedLocalesOf = NumberFormat.supportedLocalesOf;

function Collator(locales, options) {
  if (!(this instanceof Collator)) return new Collator(locales, options);
  this._locale = localeOf(locales);
  this._options = options || {};
  var self = this;
  this.compare = function (a, b) {
    a = String(a); b = String(b);
    if (self._options.sensitivity === 'base' ||
        self._options.sensitivity === 'accent') {
      a = a.toLowerCase(); b = b.toLowerCase();
    }
    if (self._options.numeric) {
      var na = parseFloat(a), nb = parseFloat(b);
      if (!isNaN(na) && !isNaN(nb) && na !== nb) {
        return na < nb ? -1 : 1;
      }
    }
    return a < b ? -1 : a > b ? 1 : 0;
  };
}
Collator.prototype.resolvedOptions = function () {
  return { locale: this._locale, usage: 'sort',
           sensitivity: this._options.sensitivity || 'variant',
           numeric: !!this._options.numeric };
};
Collator.supportedLocalesOf = NumberFormat.supportedLocalesOf;

function PluralRules(locales, options) {
  if (!(this instanceof PluralRules)) {
    return new PluralRules(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
}
PluralRules.prototype.select = function (n) {
  if (this._options.type === 'ordinal') {
    var v = Math.abs(n) % 100;
    if (v >= 11 && v <= 13) return 'other';
    switch (Math.abs(n) % 10) {
      case 1: return 'one';
      case 2: return 'two';
      case 3: return 'few';
      default: return 'other';
    }
  }
  return n === 1 ? 'one' : 'other';
};
PluralRules.prototype.resolvedOptions = function () {
  return { locale: this._locale,
           type: this._options.type || 'cardinal',
           pluralCategories: ['one', 'other'] };
};
PluralRules.supportedLocalesOf = NumberFormat.supportedLocalesOf;

function ListFormat(locales, options) {
  if (!(this instanceof ListFormat)) {
    return new ListFormat(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
}
ListFormat.prototype.format = function (list) {
  var items = [];
  list.forEach(function (x) { items.push(String(x)); });
  if (items.length === 0) return '';
  if (items.length === 1) return items[0];
  var conj = this._options.type === 'disjunction' ? ' or ' : ' and ';
  if (items.length === 2) return items[0] + conj + items[1];
  return items.slice(0, -1).join(', ') + ',' + conj +
         items[items.length - 1];
};
ListFormat.prototype.formatToParts = function (list) {
  return [{ type: 'literal', value: this.format(list) }];
};
ListFormat.prototype.resolvedOptions = function () {
  return { locale: this._locale, type: 'conjunction',
           style: 'long' };
};
ListFormat.supportedLocalesOf = NumberFormat.supportedLocalesOf;

function RelativeTimeFormat(locales, options) {
  if (!(this instanceof RelativeTimeFormat)) {
    return new RelativeTimeFormat(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
}
RelativeTimeFormat.prototype.format = function (value, unit) {
  unit = String(unit).replace(/s$/, '');
  if (value === 0 && this._options.numeric === 'auto') {
    var auto = { day: 'today', week: 'this week',
                 month: 'this month', year: 'this year',
                 hour: 'this hour', minute: 'this minute',
                 second: 'now' };
    if (auto[unit]) return auto[unit];
  }
  var abs = Math.abs(value);
  var label = abs + ' ' + unit + (abs === 1 ? '' : 's');
  return value < 0 ? label + ' ago' : 'in ' + label;
};
RelativeTimeFormat.prototype.formatToParts = function (v, u) {
  return [{ type: 'literal', value: this.format(v, u) }];
};
RelativeTimeFormat.prototype.resolvedOptions = function () {
  return { locale: this._locale, style: 'long',
           numeric: this._options.numeric || 'always' };
};
RelativeTimeFormat.supportedLocalesOf =
  NumberFormat.supportedLocalesOf;

function Segmenter(locales, options) {
  if (!(this instanceof Segmenter)) {
    return new Segmenter(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
}
Segmenter.prototype.segment = function (input) {
  input = String(input);
  var granularity = this._options.granularity || 'grapheme';
  var segments = [];
  if (granularity === 'word') {
    var re = /[A-Za-z0-9]+|[^A-Za-z0-9]+/g, m;
    while ((m = re.exec(input)) !== null) {
      segments.push({ segment: m[0], index: m.index,
                      input: input,
                      isWordLike: /[A-Za-z0-9]/.test(m[0]) });
    }
  } else if (granularity === 'sentence') {
    var parts = input.match(/[^.!?]+[.!?]*\s*/g) || [];
    var idx = 0;
    parts.forEach(function (p) {
      segments.push({ segment: p, index: idx, input: input });
      idx += p.length;
    });
  } else {
    for (var i = 0; i < input.length; i++) {
      segments.push({ segment: input.charAt(i), index: i,
                      input: input });
    }
  }
  segments.containing = function (index) {
    for (var i = 0; i < segments.length; i++) {
      var s = segments[i];
      if (index >= s.index &&
          index < s.index + s.segment.length) return s;
    }
    return undefined;
  };
  return segments;
};
Segmenter.prototype.resolvedOptions = function () {
  return { locale: this._locale,
           granularity: this._options.granularity || 'grapheme' };
};
Segmenter.supportedLocalesOf = NumberFormat.supportedLocalesOf;

function DisplayNames(locales, options) {
  if (!(this instanceof DisplayNames)) {
    return new DisplayNames(locales, options);
  }
  this._locale = localeOf(locales);
  this._options = options || {};
}
DisplayNames.prototype.of = function (code) {
  var type = this._options.type || 'language';
  if (type === 'currency') return CURRENCY[code] || code;
  if (type === 'calendar') return code === 'gregory'
    ? 'Gregorian Calendar' : code;
  var langs = { en: 'English', fr: 'French', de: 'German',
    es: 'Spanish', it: 'Italian', pt: 'Portuguese',
    nl: 'Dutch', sv: 'Swedish', ja: 'Japanese',
    zh: 'Chinese', ko: 'Korean', ru: 'Russian',
    ar: 'Arabic', hi: 'Hindi', cy: 'Welsh' };
  var regions = { GB: 'United Kingdom', US: 'United States',
    FR: 'France', DE: 'Germany', ES: 'Spain', IT: 'Italy',
    JP: 'Japan', CN: 'China', AU: 'Australia',
    CA: 'Canada', IE: 'Ireland', NZ: 'New Zealand' };
  if (type === 'region') return regions[code] || code;
  return langs[code] || code;
};
DisplayNames.prototype.resolvedOptions = function () {
  return { locale: this._locale,
           type: this._options.type || 'language' };
};
DisplayNames.supportedLocalesOf = NumberFormat.supportedLocalesOf;

var Intl = {
  NumberFormat: NumberFormat,
  DateTimeFormat: DateTimeFormat,
  Collator: Collator,
  PluralRules: PluralRules,
  ListFormat: ListFormat,
  RelativeTimeFormat: RelativeTimeFormat,
  Segmenter: Segmenter,
  DisplayNames: DisplayNames,
  getCanonicalLocales: function (locales) {
    if (locales === undefined) return [];
    var list = Array.isArray(locales) ? locales : [locales];
    return list.map(function (l) {
      var parts = String(l).replace(/_/g, '-').split('-');
      return parts.map(function (p, i) {
        if (i === 0) return p.toLowerCase();
        if (p.length === 2) return p.toUpperCase();
        if (p.length === 4) {
          return p.charAt(0).toUpperCase() +
                 p.slice(1).toLowerCase();
        }
        return p;
      }).join('-');
    });
  },
  supportedValuesOf: function (key) {
    switch (key) {
      case 'calendar': return ['gregory'];
      case 'collation': return ['default'];
      case 'currency': return Object.keys(CURRENCY);
      case 'numberingSystem': return ['latn'];
      case 'timeZone': return ['UTC'];
      case 'unit': return ['meter', 'kilogram', 'second',
        'celsius', 'liter', 'byte', 'percent'];
      default:
        throw new RangeError('Invalid key: ' + key);
    }
  }
};
def('Intl', Intl);

// ---------------- Temporal ----------------
// Civil-date algorithms (Howard Hinnant's days_from_civil).
function daysFromCivil(y, m, d) {
  y -= m <= 2 ? 1 : 0;
  var era = Math.floor((y >= 0 ? y : y - 399) / 400);
  var yoe = y - era * 400;
  var mp = (m + 9) % 12;
  var doy = Math.floor((153 * mp + 2) / 5) + d - 1;
  var doe = yoe * 365 + Math.floor(yoe / 4) -
            Math.floor(yoe / 100) + doy;
  return era * 146097 + doe - 719468;
}
function civilFromDays(z) {
  z += 719468;
  var era = Math.floor((z >= 0 ? z : z - 146096) / 146097);
  var doe = z - era * 146097;
  var yoe = Math.floor((doe - Math.floor(doe / 1460) +
    Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
  var y = yoe + era * 400;
  var doy = doe - (365 * yoe + Math.floor(yoe / 4) -
                   Math.floor(yoe / 100));
  var mp = Math.floor((5 * doy + 2) / 153);
  var d = doy - Math.floor((153 * mp + 2) / 5) + 1;
  var m = mp + (mp < 10 ? 3 : -9);
  return [y + (m <= 2 ? 1 : 0), m, d];
}
function isLeap(y) {
  return (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
}
function daysInMonth(y, m) {
  return [31, isLeap(y) ? 29 : 28, 31, 30, 31, 30, 31, 31,
          30, 31, 30, 31][m - 1];
}
function checkDate(y, m, d) {
  if (m < 1 || m > 12 || d < 1 || d > daysInMonth(y, m)) {
    throw new RangeError('Invalid date: ' + y + '-' + m + '-' + d);
  }
}
function parseISODate(s) {
  var m = /^([+-]?\d{4,6})-(\d{2})-(\d{2})/.exec(s);
  if (!m) throw new RangeError('Invalid ISO date: ' + s);
  return [parseInt(m[1], 10), parseInt(m[2], 10),
          parseInt(m[3], 10)];
}
function parseISOTime(s) {
  var m = /(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,9}))?)?/
    .exec(s);
  if (!m) return [0, 0, 0, 0, 0, 0];
  var frac = (m[4] || '') + '000000000';
  return [parseInt(m[1], 10), parseInt(m[2], 10),
          parseInt(m[3] || '0', 10),
          parseInt(frac.slice(0, 3), 10),
          parseInt(frac.slice(3, 6), 10),
          parseInt(frac.slice(6, 9), 10)];
}
function fmtDate(y, m, d) {
  var ys = y < 0 || y > 9999
    ? (y < 0 ? '-' : '+') +
      ('000000' + Math.abs(y)).slice(-6)
    : ('0000' + y).slice(-4);
  return ys + '-' + pad2(m) + '-' + pad2(d);
}
function fmtTime(h, mi, s, ms, us, ns) {
  var out = pad2(h) + ':' + pad2(mi) + ':' + pad2(s);
  var frac = '';
  if (ms || us || ns) {
    frac = ('00' + ms).slice(-3) + ('00' + us).slice(-3) +
           ('00' + ns).slice(-3);
    frac = frac.replace(/0+$/, '');
  }
  return frac ? out + '.' + frac : out;
}
function Duration(years, months, weeks, days, hours, minutes,
                  seconds, milliseconds, microseconds,
                  nanoseconds) {
  if (!(this instanceof Duration)) {
    throw new TypeError("Constructor Duration requires 'new'");
  }
  var vals = [years, months, weeks, days, hours, minutes,
              seconds, milliseconds, microseconds, nanoseconds];
  var sign = 0;
  for (var i = 0; i < vals.length; i++) {
    var v = vals[i] === undefined ? 0 : Number(vals[i]);
    if (!isFinite(v) || Math.floor(v) !== v) {
      throw new RangeError('Duration fields must be integers');
    }
    if (v !== 0) {
      var s = v > 0 ? 1 : -1;
      if (sign !== 0 && sign !== s) {
        throw new RangeError(
          'Duration fields must not have mixed signs');
      }
      sign = s;
    }
    vals[i] = v;
  }
  this.years = vals[0]; this.months = vals[1];
  this.weeks = vals[2]; this.days = vals[3];
  this.hours = vals[4]; this.minutes = vals[5];
  this.seconds = vals[6]; this.milliseconds = vals[7];
  this.microseconds = vals[8]; this.nanoseconds = vals[9];
  this.sign = sign;
  this.blank = sign === 0;
}
Duration.from = function (item) {
  if (item instanceof Duration) return item;
  if (typeof item === 'string') {
    var m = /^([+-])?P(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)(?:\.(\d{1,9}))?S)?)?$/
      .exec(item);
    if (!m) throw new RangeError('Invalid duration: ' + item);
    var sign = m[1] === '-' ? -1 : 1;
    var frac = ((m[9] || '') + '000000000');
    return new Duration(
      sign * (+(m[2] || 0)), sign * (+(m[3] || 0)),
      sign * (+(m[4] || 0)), sign * (+(m[5] || 0)),
      sign * (+(m[6] || 0)), sign * (+(m[7] || 0)),
      sign * (+(m[8] || 0)),
      sign * parseInt(frac.slice(0, 3), 10),
      sign * parseInt(frac.slice(3, 6), 10),
      sign * parseInt(frac.slice(6, 9), 10));
  }
  item = item || {};
  return new Duration(item.years, item.months, item.weeks,
    item.days, item.hours, item.minutes, item.seconds,
    item.milliseconds, item.microseconds, item.nanoseconds);
};
Duration.prototype.toString = function () {
  if (this.blank) return 'PT0S';
  var out = (this.sign < 0 ? '-P' : 'P');
  var a = Math.abs;
  if (this.years) out += a(this.years) + 'Y';
  if (this.months) out += a(this.months) + 'M';
  if (this.weeks) out += a(this.weeks) + 'W';
  if (this.days) out += a(this.days) + 'D';
  var time = '';
  if (this.hours) time += a(this.hours) + 'H';
  if (this.minutes) time += a(this.minutes) + 'M';
  var sec = a(this.seconds);
  var frac = '';
  if (this.milliseconds || this.microseconds ||
      this.nanoseconds) {
    frac = ('00' + a(this.milliseconds)).slice(-3) +
           ('00' + a(this.microseconds)).slice(-3) +
           ('00' + a(this.nanoseconds)).slice(-3);
    frac = frac.replace(/0+$/, '');
  }
  if (sec || frac) time += sec + (frac ? '.' + frac : '') + 'S';
  if (time) out += 'T' + time;
  return out;
};
Duration.prototype.negated = function () {
  return new Duration(-this.years, -this.months, -this.weeks,
    -this.days, -this.hours, -this.minutes, -this.seconds,
    -this.milliseconds, -this.microseconds,
    -this.nanoseconds);
};
Duration.prototype.abs = function () {
  return this.sign < 0 ? this.negated() : this;
};
Duration.prototype.with = function (fields) {
  var d = { years: this.years, months: this.months,
    weeks: this.weeks, days: this.days, hours: this.hours,
    minutes: this.minutes, seconds: this.seconds,
    milliseconds: this.milliseconds,
    microseconds: this.microseconds,
    nanoseconds: this.nanoseconds };
  for (var k in fields) d[k] = fields[k];
  return Duration.from(d);
};
Duration.prototype.total = function (options) {
  var unit = typeof options === 'string'
    ? options : (options && options.unit);
  var ns = (((((this.hours * 60 + this.minutes) * 60 +
    this.seconds) * 1000 + this.milliseconds) * 1000 +
    this.microseconds) * 1000 + this.nanoseconds);
  var days = this.days + this.weeks * 7;
  if (this.years || this.months) {
    throw new RangeError(
      'total() of calendar units needs a relativeTo date');
  }
  switch (unit) {
    case 'day': return days + ns / 86400000000000;
    case 'hour': return days * 24 + ns / 3600000000000;
    case 'minute': return days * 1440 + ns / 60000000000;
    case 'second': return days * 86400 + ns / 1000000000;
    case 'millisecond':
      return days * 86400000 + ns / 1000000;
    case 'microsecond':
      return days * 86400000000 + ns / 1000;
    case 'nanosecond': return days * 86400000000000 + ns;
    default:
      throw new RangeError('Invalid unit: ' + unit);
  }
};
Duration.compare = function (a, b) {
  a = Duration.from(a); b = Duration.from(b);
  var ta = a.total('nanosecond'), tb = b.total('nanosecond');
  return ta < tb ? -1 : ta > tb ? 1 : 0;
};

function addDurationToDate(y, m, d, dur) {
  y += dur.years;
  m += dur.months;
  while (m > 12) { m -= 12; y++; }
  while (m < 1) { m += 12; y--; }
  d = Math.min(d, daysInMonth(y, m));
  var days = daysFromCivil(y, m, d) + dur.weeks * 7 + dur.days;
  return civilFromDays(days);
}
function PlainDate(year, month, day) {
  if (!(this instanceof PlainDate)) {
    throw new TypeError("Constructor PlainDate requires 'new'");
  }
  year = Number(year); month = Number(month); day = Number(day);
  checkDate(year, month, day);
  this.year = year; this.month = month; this.day = day;
  this.calendarId = 'iso8601';
  this.era = undefined; this.eraYear = undefined;
}
Object.defineProperties(PlainDate.prototype, {
  monthCode: { get: function () {
    return 'M' + pad2(this.month); } },
  dayOfWeek: { get: function () {
    var days = daysFromCivil(this.year, this.month, this.day);
    return ((days + 3) % 7 + 7) % 7 + 1; } },
  dayOfYear: { get: function () {
    return daysFromCivil(this.year, this.month, this.day) -
           daysFromCivil(this.year, 1, 1) + 1; } },
  weekOfYear: { get: function () {
    var dow = this.dayOfWeek;
    var thursday = this.add({ days: 4 - dow });
    var jan1 = new PlainDate(thursday.year, 1, 1);
    return Math.floor((thursday.dayOfYear - 1) / 7) + 1 +
      (jan1.dayOfWeek > 4 ? 0 : 0); } },
  yearOfWeek: { get: function () {
    return this.add({ days: 4 - this.dayOfWeek }).year; } },
  daysInWeek: { get: function () { return 7; } },
  daysInMonth: { get: function () {
    return daysInMonth(this.year, this.month); } },
  daysInYear: { get: function () {
    return isLeap(this.year) ? 366 : 365; } },
  monthsInYear: { get: function () { return 12; } },
  inLeapYear: { get: function () { return isLeap(this.year); } }
});
PlainDate.from = function (item) {
  if (item instanceof PlainDate) return item;
  if (typeof item === 'string') {
    var p = parseISODate(item);
    return new PlainDate(p[0], p[1], p[2]);
  }
  item = item || {};
  return new PlainDate(item.year, item.month, item.day);
};
PlainDate.compare = function (a, b) {
  a = PlainDate.from(a); b = PlainDate.from(b);
  var da = daysFromCivil(a.year, a.month, a.day);
  var db = daysFromCivil(b.year, b.month, b.day);
  return da < db ? -1 : da > db ? 1 : 0;
};
PlainDate.prototype.toString = function () {
  return fmtDate(this.year, this.month, this.day);
};
PlainDate.prototype.toJSON = PlainDate.prototype.toString;
PlainDate.prototype.valueOf = function () {
  throw new TypeError(
    'Cannot convert PlainDate to a primitive value');
};
PlainDate.prototype.equals = function (other) {
  return PlainDate.compare(this, other) === 0;
};
PlainDate.prototype.add = function (duration) {
  var dur = Duration.from(duration);
  var p = addDurationToDate(this.year, this.month, this.day, dur);
  return new PlainDate(p[0], p[1], p[2]);
};
PlainDate.prototype.subtract = function (duration) {
  return this.add(Duration.from(duration).negated());
};
PlainDate.prototype.with = function (fields) {
  return new PlainDate(
    fields.year !== undefined ? fields.year : this.year,
    fields.month !== undefined ? fields.month : this.month,
    fields.day !== undefined ? fields.day : this.day);
};
PlainDate.prototype.until = function (other, options) {
  other = PlainDate.from(other);
  var unit = (options && options.largestUnit) || 'day';
  var sign = PlainDate.compare(other, this) < 0 ? -1 : 1;
  var from = sign > 0 ? this : other;
  var to = sign > 0 ? other : this;
  var years = 0, months = 0;
  if (unit === 'year' || unit === 'month') {
    if (unit === 'year') {
      while (PlainDate.compare(
          from.add({ years: years + 1 }), to) <= 0) years++;
    }
    while (PlainDate.compare(
        from.add({ years: years, months: months + 1 }),
        to) <= 0) months++;
  }
  var base = from.add({ years: years, months: months });
  var days = daysFromCivil(to.year, to.month, to.day) -
             daysFromCivil(base.year, base.month, base.day);
  var weeks = 0;
  if (unit === 'week') {
    weeks = Math.floor(days / 7);
    days -= weeks * 7;
  }
  return new Duration(sign * years, sign * months,
    sign * weeks, sign * days);
};
PlainDate.prototype.since = function (other, options) {
  return PlainDate.from(other).until(this, options);
};
PlainDate.prototype.toPlainDateTime = function (time) {
  var t = time ? PlainTime.from(time) : new PlainTime(0, 0, 0);
  return new PlainDateTime(this.year, this.month, this.day,
    t.hour, t.minute, t.second, t.millisecond,
    t.microsecond, t.nanosecond);
};
PlainDate.prototype.toZonedDateTime = function (options) {
  var tz = typeof options === 'string' ? options
    : (options && options.timeZone) || 'UTC';
  return ZonedDateTime.from(
    this.toString() + 'T00:00:00[' + tz + ']');
};

function PlainTime(hour, minute, second, millisecond,
                   microsecond, nanosecond) {
  if (!(this instanceof PlainTime)) {
    throw new TypeError("Constructor PlainTime requires 'new'");
  }
  this.hour = hour || 0; this.minute = minute || 0;
  this.second = second || 0;
  this.millisecond = millisecond || 0;
  this.microsecond = microsecond || 0;
  this.nanosecond = nanosecond || 0;
  if (this.hour > 23 || this.minute > 59 || this.second > 59 ||
      this.hour < 0 || this.minute < 0 || this.second < 0) {
    throw new RangeError('Invalid time');
  }
}
PlainTime.from = function (item) {
  if (item instanceof PlainTime) return item;
  if (typeof item === 'string') {
    var t = parseISOTime(item);
    return new PlainTime(t[0], t[1], t[2], t[3], t[4], t[5]);
  }
  item = item || {};
  return new PlainTime(item.hour, item.minute, item.second,
    item.millisecond, item.microsecond, item.nanosecond);
};
PlainTime.compare = function (a, b) {
  a = PlainTime.from(a); b = PlainTime.from(b);
  var fields = ['hour', 'minute', 'second', 'millisecond',
                'microsecond', 'nanosecond'];
  for (var i = 0; i < fields.length; i++) {
    if (a[fields[i]] !== b[fields[i]]) {
      return a[fields[i]] < b[fields[i]] ? -1 : 1;
    }
  }
  return 0;
};
PlainTime.prototype.toString = function () {
  return fmtTime(this.hour, this.minute, this.second,
    this.millisecond, this.microsecond, this.nanosecond);
};
PlainTime.prototype.toJSON = PlainTime.prototype.toString;
PlainTime.prototype.valueOf = function () {
  throw new TypeError(
    'Cannot convert PlainTime to a primitive value');
};
PlainTime.prototype.equals = function (other) {
  return PlainTime.compare(this, other) === 0;
};
function timeToNs(t) {
  return (((((t.hour * 60 + t.minute) * 60 + t.second) * 1000 +
    t.millisecond) * 1000 + t.microsecond) * 1000 +
    t.nanosecond);
}
function nsToTime(ns) {
  var day = 86400000000000;
  ns = ((ns % day) + day) % day;
  var h = Math.floor(ns / 3600000000000); ns -= h * 3600000000000;
  var mi = Math.floor(ns / 60000000000); ns -= mi * 60000000000;
  var s = Math.floor(ns / 1000000000); ns -= s * 1000000000;
  var ms = Math.floor(ns / 1000000); ns -= ms * 1000000;
  var us = Math.floor(ns / 1000); ns -= us * 1000;
  return new PlainTime(h, mi, s, ms, us, ns);
}
PlainTime.prototype.add = function (duration) {
  var dur = Duration.from(duration);
  return nsToTime(timeToNs(this) + dur.total('nanosecond') -
    (dur.days + dur.weeks * 7) * 86400000000000);
};
PlainTime.prototype.subtract = function (duration) {
  return this.add(Duration.from(duration).negated());
};
PlainTime.prototype.with = function (fields) {
  var t = { hour: this.hour, minute: this.minute,
    second: this.second, millisecond: this.millisecond,
    microsecond: this.microsecond,
    nanosecond: this.nanosecond };
  for (var k in fields) t[k] = fields[k];
  return PlainTime.from(t);
};
PlainTime.prototype.until = function (other) {
  other = PlainTime.from(other);
  var diff = timeToNs(other) - timeToNs(this);
  var sign = diff < 0 ? -1 : 1;
  diff = Math.abs(diff);
  var h = Math.floor(diff / 3600000000000);
  diff -= h * 3600000000000;
  var mi = Math.floor(diff / 60000000000);
  diff -= mi * 60000000000;
  var s = Math.floor(diff / 1000000000);
  diff -= s * 1000000000;
  var ms = Math.floor(diff / 1000000);
  diff -= ms * 1000000;
  var us = Math.floor(diff / 1000);
  var ns = diff - us * 1000;
  return new Duration(0, 0, 0, 0, sign * h, sign * mi,
    sign * s, sign * ms, sign * us, sign * ns);
};
PlainTime.prototype.since = function (other) {
  return PlainTime.from(other).until(this);
};

function PlainDateTime(year, month, day, hour, minute, second,
                       millisecond, microsecond, nanosecond) {
  if (!(this instanceof PlainDateTime)) {
    throw new TypeError(
      "Constructor PlainDateTime requires 'new'");
  }
  checkDate(year, month, day);
  this.year = year; this.month = month; this.day = day;
  this.hour = hour || 0; this.minute = minute || 0;
  this.second = second || 0;
  this.millisecond = millisecond || 0;
  this.microsecond = microsecond || 0;
  this.nanosecond = nanosecond || 0;
  this.calendarId = 'iso8601';
}
Object.defineProperties(PlainDateTime.prototype, {
  dayOfWeek: { get: function () {
    return this.toPlainDate().dayOfWeek; } },
  dayOfYear: { get: function () {
    return this.toPlainDate().dayOfYear; } },
  daysInMonth: { get: function () {
    return daysInMonth(this.year, this.month); } },
  daysInYear: { get: function () {
    return isLeap(this.year) ? 366 : 365; } },
  inLeapYear: { get: function () { return isLeap(this.year); } },
  monthCode: { get: function () {
    return 'M' + pad2(this.month); } }
});
PlainDateTime.from = function (item) {
  if (item instanceof PlainDateTime) return item;
  if (typeof item === 'string') {
    var p = parseISODate(item);
    var t = parseISOTime(item.slice(10));
    return new PlainDateTime(p[0], p[1], p[2], t[0], t[1],
      t[2], t[3], t[4], t[5]);
  }
  item = item || {};
  return new PlainDateTime(item.year, item.month, item.day,
    item.hour, item.minute, item.second, item.millisecond,
    item.microsecond, item.nanosecond);
};
PlainDateTime.compare = function (a, b) {
  a = PlainDateTime.from(a); b = PlainDateTime.from(b);
  var c = PlainDate.compare(a.toPlainDate(), b.toPlainDate());
  return c !== 0 ? c
    : PlainTime.compare(a.toPlainTime(), b.toPlainTime());
};
PlainDateTime.prototype.toPlainDate = function () {
  return new PlainDate(this.year, this.month, this.day);
};
PlainDateTime.prototype.toPlainTime = function () {
  return new PlainTime(this.hour, this.minute, this.second,
    this.millisecond, this.microsecond, this.nanosecond);
};
PlainDateTime.prototype.toString = function () {
  return fmtDate(this.year, this.month, this.day) + 'T' +
    fmtTime(this.hour, this.minute, this.second,
      this.millisecond, this.microsecond, this.nanosecond);
};
PlainDateTime.prototype.toJSON = PlainDateTime.prototype.toString;
PlainDateTime.prototype.valueOf = function () {
  throw new TypeError(
    'Cannot convert PlainDateTime to a primitive value');
};
PlainDateTime.prototype.equals = function (other) {
  return PlainDateTime.compare(this, other) === 0;
};
PlainDateTime.prototype.add = function (duration) {
  var dur = Duration.from(duration);
  var p = addDurationToDate(this.year, this.month, this.day, dur);
  var ns = timeToNs(this.toPlainTime()) +
    (dur.hours * 3600 + dur.minutes * 60 + dur.seconds) *
      1000000000 +
    (dur.milliseconds * 1000 + dur.microseconds) * 1000 +
    dur.nanoseconds;
  var dayNs = 86400000000000;
  var extraDays = Math.floor(ns / dayNs);
  ns -= extraDays * dayNs;
  var date = civilFromDays(
    daysFromCivil(p[0], p[1], p[2]) + extraDays);
  var t = nsToTime(ns);
  return new PlainDateTime(date[0], date[1], date[2], t.hour,
    t.minute, t.second, t.millisecond, t.microsecond,
    t.nanosecond);
};
PlainDateTime.prototype.subtract = function (duration) {
  return this.add(Duration.from(duration).negated());
};
PlainDateTime.prototype.with = function (fields) {
  var o = { year: this.year, month: this.month, day: this.day,
    hour: this.hour, minute: this.minute, second: this.second,
    millisecond: this.millisecond,
    microsecond: this.microsecond,
    nanosecond: this.nanosecond };
  for (var k in fields) o[k] = fields[k];
  return PlainDateTime.from(o);
};
PlainDateTime.prototype.until = function (other, options) {
  other = PlainDateTime.from(other);
  var unit = (options && options.largestUnit) || 'day';
  if (unit === 'year' || unit === 'month' || unit === 'week' ||
      unit === 'day') {
    var dateDur = this.toPlainDate().until(
      other.toPlainDate(), options);
    var timeDiff = timeToNs(other.toPlainTime()) -
                   timeToNs(this.toPlainTime());
    var days = dateDur.days + dateDur.weeks * 7;
    if (dateDur.sign > 0 && timeDiff < 0) {
      days -= 1; timeDiff += 86400000000000;
    } else if (dateDur.sign < 0 && timeDiff > 0) {
      days += 1; timeDiff -= 86400000000000;
    }
    var sign = timeDiff < 0 ? -1 : 1;
    var td = new PlainTime(0, 0, 0).until(nsToTime(
      Math.abs(timeDiff)));
    return new Duration(dateDur.years, dateDur.months,
      unit === 'week' ? Math.floor(days / 7) : 0,
      unit === 'week' ? days % 7 : days,
      sign * td.hours, sign * td.minutes, sign * td.seconds,
      sign * td.milliseconds, sign * td.microseconds,
      sign * td.nanoseconds);
  }
  var totalNs = (daysFromCivil(other.year, other.month,
      other.day) - daysFromCivil(this.year, this.month,
      this.day)) * 86400000000000 +
    timeToNs(other.toPlainTime()) -
    timeToNs(this.toPlainTime());
  var sign2 = totalNs < 0 ? -1 : 1;
  var abs = Math.abs(totalNs);
  var h = Math.floor(abs / 3600000000000);
  abs -= h * 3600000000000;
  var mi = Math.floor(abs / 60000000000);
  abs -= mi * 60000000000;
  var s = Math.floor(abs / 1000000000);
  abs -= s * 1000000000;
  var ms = Math.floor(abs / 1000000);
  abs -= ms * 1000000;
  var us = Math.floor(abs / 1000);
  var ns = abs - us * 1000;
  return new Duration(0, 0, 0, 0, sign2 * h, sign2 * mi,
    sign2 * s, sign2 * ms, sign2 * us, sign2 * ns);
};
PlainDateTime.prototype.since = function (other, options) {
  return PlainDateTime.from(other).until(this, options);
};
PlainDateTime.prototype.toZonedDateTime = function (tz) {
  tz = typeof tz === 'string' ? tz
    : (tz && tz.timeZone) || 'UTC';
  return ZonedDateTime.from(this.toString() + '[' + tz + ']');
};

function Instant(epochMilliseconds) {
  if (!(this instanceof Instant)) {
    throw new TypeError("Constructor Instant requires 'new'");
  }
  this._ms = Number(epochMilliseconds);
}
Object.defineProperties(Instant.prototype, {
  epochMilliseconds: { get: function () { return this._ms; } },
  epochSeconds: { get: function () {
    return Math.floor(this._ms / 1000); } },
  epochNanoseconds: { get: function () {
    return this._ms * 1000000; } },
  epochMicroseconds: { get: function () {
    return this._ms * 1000; } }
});
Instant.from = function (item) {
  if (item instanceof Instant) return item;
  if (typeof item === 'string') {
    var ms = Date.parse(item);
    if (isNaN(ms)) {
      throw new RangeError('Invalid instant: ' + item);
    }
    return new Instant(ms);
  }
  throw new TypeError('Invalid Instant');
};
Instant.fromEpochMilliseconds = function (ms) {
  return new Instant(ms);
};
Instant.fromEpochSeconds = function (s) {
  return new Instant(s * 1000);
};
Instant.fromEpochNanoseconds = function (ns) {
  return new Instant(Math.floor(Number(ns) / 1000000));
};
Instant.fromEpochMicroseconds = function (us) {
  return new Instant(Math.floor(Number(us) / 1000));
};
Instant.compare = function (a, b) {
  a = Instant.from(a); b = Instant.from(b);
  return a._ms < b._ms ? -1 : a._ms > b._ms ? 1 : 0;
};
Instant.prototype.toString = function () {
  return new Date(this._ms).toISOString();
};
Instant.prototype.toJSON = Instant.prototype.toString;
Instant.prototype.valueOf = function () {
  throw new TypeError(
    'Cannot convert Instant to a primitive value');
};
Instant.prototype.equals = function (other) {
  return Instant.compare(this, other) === 0;
};
Instant.prototype.add = function (duration) {
  var dur = Duration.from(duration);
  if (dur.years || dur.months || dur.weeks) {
    throw new RangeError(
      'Instant arithmetic cannot use calendar units');
  }
  return new Instant(this._ms +
    dur.total('millisecond'));
};
Instant.prototype.subtract = function (duration) {
  return this.add(Duration.from(duration).negated());
};
Instant.prototype.until = function (other) {
  other = Instant.from(other);
  var diff = other._ms - this._ms;
  var sign = diff < 0 ? -1 : 1;
  diff = Math.abs(diff);
  var h = Math.floor(diff / 3600000); diff -= h * 3600000;
  var mi = Math.floor(diff / 60000); diff -= mi * 60000;
  var s = Math.floor(diff / 1000); diff -= s * 1000;
  return new Duration(0, 0, 0, 0, sign * h, sign * mi,
    sign * s, sign * diff);
};
Instant.prototype.since = function (other) {
  return Instant.from(other).until(this);
};
Instant.prototype.toZonedDateTimeISO = function (tz) {
  tz = tz || 'UTC';
  var offset = zoneOffsetMinutes(tz);
  var local = new Date(this._ms + offset * 60000);
  return new ZonedDateTime(this._ms, tz);
};

function zoneOffsetMinutes(tz) {
  if (tz === 'UTC' || tz === 'Etc/UTC' || tz === 'Z') return 0;
  var m = /^([+-])(\d{2}):?(\d{2})$/.exec(tz);
  if (m) {
    var v = parseInt(m[2], 10) * 60 + parseInt(m[3], 10);
    return m[1] === '-' ? -v : v;
  }
  throw new RangeError(
    'Named time zone not supported (UTC/fixed offset only): ' +
    tz);
}
function ZonedDateTime(epochMilliseconds, timeZone) {
  if (!(this instanceof ZonedDateTime)) {
    throw new TypeError(
      "Constructor ZonedDateTime requires 'new'");
  }
  this._ms = Number(epochMilliseconds);
  this.timeZoneId = timeZone || 'UTC';
  this.calendarId = 'iso8601';
  var offset = zoneOffsetMinutes(this.timeZoneId);
  var local = new Date(this._ms + offset * 60000);
  this.year = local.getUTCFullYear();
  this.month = local.getUTCMonth() + 1;
  this.day = local.getUTCDate();
  this.hour = local.getUTCHours();
  this.minute = local.getUTCMinutes();
  this.second = local.getUTCSeconds();
  this.millisecond = local.getUTCMilliseconds();
  this.microsecond = 0;
  this.nanosecond = 0;
  this.offsetNanoseconds = offset * 60000000000;
  var sign = offset < 0 ? '-' : '+';
  var ao = Math.abs(offset);
  this.offset = sign + pad2(Math.floor(ao / 60)) + ':' +
                pad2(ao % 60);
}
Object.defineProperties(ZonedDateTime.prototype, {
  epochMilliseconds: { get: function () { return this._ms; } },
  epochNanoseconds: { get: function () {
    return this._ms * 1000000; } },
  dayOfWeek: { get: function () {
    return this.toPlainDate().dayOfWeek; } },
  dayOfYear: { get: function () {
    return this.toPlainDate().dayOfYear; } },
  daysInMonth: { get: function () {
    return daysInMonth(this.year, this.month); } },
  inLeapYear: { get: function () { return isLeap(this.year); } },
  monthCode: { get: function () {
    return 'M' + pad2(this.month); } }
});
ZonedDateTime.from = function (item) {
  if (item instanceof ZonedDateTime) return item;
  if (typeof item === 'string') {
    var tzMatch = /\[([^\]]+)\]$/.exec(item);
    var tz = tzMatch ? tzMatch[1] : 'UTC';
    var body = tzMatch ? item.slice(0, tzMatch.index) : item;
    var offset = zoneOffsetMinutes(tz);
    var p = parseISODate(body);
    var t = parseISOTime(body.slice(10));
    var utcMs = Date.UTC(p[0], p[1] - 1, p[2], t[0], t[1],
      t[2], t[3]) - offset * 60000;
    return new ZonedDateTime(utcMs, tz);
  }
  item = item || {};
  var tz2 = item.timeZone || 'UTC';
  var offset2 = zoneOffsetMinutes(tz2);
  var ms = Date.UTC(item.year, item.month - 1, item.day,
    item.hour || 0, item.minute || 0, item.second || 0,
    item.millisecond || 0) - offset2 * 60000;
  return new ZonedDateTime(ms, tz2);
};
ZonedDateTime.compare = function (a, b) {
  a = ZonedDateTime.from(a); b = ZonedDateTime.from(b);
  return a._ms < b._ms ? -1 : a._ms > b._ms ? 1 : 0;
};
ZonedDateTime.prototype.toPlainDate = function () {
  return new PlainDate(this.year, this.month, this.day);
};
ZonedDateTime.prototype.toPlainTime = function () {
  return new PlainTime(this.hour, this.minute, this.second,
    this.millisecond, this.microsecond, this.nanosecond);
};
ZonedDateTime.prototype.toPlainDateTime = function () {
  return new PlainDateTime(this.year, this.month, this.day,
    this.hour, this.minute, this.second, this.millisecond,
    this.microsecond, this.nanosecond);
};
ZonedDateTime.prototype.toInstant = function () {
  return new Instant(this._ms);
};
ZonedDateTime.prototype.toString = function () {
  return fmtDate(this.year, this.month, this.day) + 'T' +
    fmtTime(this.hour, this.minute, this.second,
      this.millisecond, this.microsecond, this.nanosecond) +
    this.offset + '[' + this.timeZoneId + ']';
};
ZonedDateTime.prototype.toJSON = ZonedDateTime.prototype.toString;
ZonedDateTime.prototype.valueOf = function () {
  throw new TypeError(
    'Cannot convert ZonedDateTime to a primitive value');
};
ZonedDateTime.prototype.equals = function (other) {
  other = ZonedDateTime.from(other);
  return this._ms === other._ms &&
         this.timeZoneId === other.timeZoneId;
};
ZonedDateTime.prototype.add = function (duration) {
  var dur = Duration.from(duration);
  if (dur.years || dur.months || dur.weeks || dur.days) {
    var pdt = this.toPlainDateTime().add(dur);
    return ZonedDateTime.from(
      pdt.toString() + '[' + this.timeZoneId + ']');
  }
  return new ZonedDateTime(
    this._ms + dur.total('millisecond'), this.timeZoneId);
};
ZonedDateTime.prototype.subtract = function (duration) {
  return this.add(Duration.from(duration).negated());
};
ZonedDateTime.prototype.with = function (fields) {
  var pdt = this.toPlainDateTime().with(fields);
  return ZonedDateTime.from(
    pdt.toString() + '[' + this.timeZoneId + ']');
};
ZonedDateTime.prototype.until = function (other, options) {
  other = ZonedDateTime.from(other);
  return this.toInstant().until(other.toInstant());
};
ZonedDateTime.prototype.since = function (other, options) {
  return ZonedDateTime.from(other).until(this, options);
};
ZonedDateTime.prototype.startOfDay = function () {
  return ZonedDateTime.from(fmtDate(this.year, this.month,
    this.day) + 'T00:00:00[' + this.timeZoneId + ']');
};

var Temporal = {
  PlainDate: PlainDate,
  PlainTime: PlainTime,
  PlainDateTime: PlainDateTime,
  PlainYearMonth: function (year, month) {
    this.year = year; this.month = month;
    this.calendarId = 'iso8601';
  },
  PlainMonthDay: function (month, day) {
    this.month = month; this.day = day;
    this.calendarId = 'iso8601';
  },
  ZonedDateTime: ZonedDateTime,
  Instant: Instant,
  Duration: Duration,
  Now: {
    instant: function () { return new Instant(Date.now()); },
    timeZoneId: function () { return 'UTC'; },
    plainDateTimeISO: function (tz) {
      return new Instant(Date.now())
        .toZonedDateTimeISO(tz || 'UTC').toPlainDateTime();
    },
    plainDateISO: function (tz) {
      return Temporal.Now.plainDateTimeISO(tz).toPlainDate();
    },
    plainTimeISO: function (tz) {
      return Temporal.Now.plainDateTimeISO(tz).toPlainTime();
    },
    zonedDateTimeISO: function (tz) {
      return new Instant(Date.now())
        .toZonedDateTimeISO(tz || 'UTC');
    }
  }
};
Temporal.PlainYearMonth.prototype.toString = function () {
  return fmtDate(this.year, this.month, 1).slice(0, 7);
};
Temporal.PlainYearMonth.from = function (item) {
  if (typeof item === 'string') {
    var p = parseISODate(item + '-01');
    return new Temporal.PlainYearMonth(p[0], p[1]);
  }
  return new Temporal.PlainYearMonth(item.year, item.month);
};
Temporal.PlainMonthDay.prototype.toString = function () {
  return '--' + pad2(this.month) + '-' + pad2(this.day);
};
Temporal.PlainMonthDay.from = function (item) {
  if (typeof item === 'string') {
    var m = /(\d{2})-(\d{2})$/.exec(item);
    return new Temporal.PlainMonthDay(
      parseInt(m[1], 10), parseInt(m[2], 10));
  }
  return new Temporal.PlainMonthDay(item.month, item.day);
};
def('Temporal', Temporal);

// ---------------- IndexedDB ----------------
// In-memory model persisted to localStorage as JSON.
// Requests complete asynchronously (microtask queue via
// setTimeout 0); transactions fire complete after their
// requests drain.
var idbMemory = {};
function idbLoad(name) {
  if (idbMemory[name]) return idbMemory[name];
  var data = null;
  try {
    var raw = localStorage.getItem('__idb__:' + name);
    if (raw) data = JSON.parse(raw);
  } catch (e) { data = null; }
  if (!data) data = { version: 0, stores: {} };
  idbMemory[name] = data;
  return data;
}
function idbSave(name) {
  try {
    localStorage.setItem('__idb__:' + name,
      JSON.stringify(idbMemory[name]));
  } catch (e) { /* quota/unavailable: memory only */ }
}
function idbClone(v) {
  if (v === undefined) return undefined;
  return JSON.parse(JSON.stringify(v));
}
function idbKeyCompare(a, b) {
  if (typeof a === 'number' && typeof b === 'number') {
    return a < b ? -1 : a > b ? 1 : 0;
  }
  a = String(a); b = String(b);
  return a < b ? -1 : a > b ? 1 : 0;
}
function IDBRequest() {
  this.result = undefined;
  this.error = null;
  this.source = null;
  this.transaction = null;
  this.readyState = 'pending';
  this.onsuccess = null;
  this.onerror = null;
  this._listeners = {};
}
IDBRequest.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || [])
    .push(fn);
};
IDBRequest.prototype.removeEventListener = function (type, fn) {
  var list = this._listeners[type] || [];
  var i = list.indexOf(fn);
  if (i !== -1) list.splice(i, 1);
};
function idbFire(target, type) {
  var event = { type: type, target: target,
                currentTarget: target,
                preventDefault: function () {},
                stopPropagation: function () {} };
  var handler = target['on' + type];
  if (typeof handler === 'function') handler.call(target, event);
  var list = (target._listeners && target._listeners[type]) ||
             [];
  list.slice().forEach(function (fn) {
    fn.call(target, event);
  });
  return event;
}
function idbSucceed(req, result) {
  req.result = result;
  req.readyState = 'done';
  idbFire(req, 'success');
}
function idbFail(req, error) {
  req.error = error;
  req.readyState = 'done';
  idbFire(req, 'error');
}
function domError(name, message) {
  try {
    return new DOMException(message || name, name);
  } catch (e) {
    var err = new Error(message || name);
    err.name = name;
    return err;
  }
}
function IDBKeyRange(lower, upper, lowerOpen, upperOpen) {
  this.lower = lower;
  this.upper = upper;
  this.lowerOpen = !!lowerOpen;
  this.upperOpen = !!upperOpen;
}
IDBKeyRange.only = function (value) {
  return new IDBKeyRange(value, value, false, false);
};
IDBKeyRange.lowerBound = function (lower, open) {
  return new IDBKeyRange(lower, undefined, open, false);
};
IDBKeyRange.upperBound = function (upper, open) {
  return new IDBKeyRange(undefined, upper, false, open);
};
IDBKeyRange.bound = function (lower, upper, lowerOpen,
                              upperOpen) {
  return new IDBKeyRange(lower, upper, lowerOpen, upperOpen);
};
IDBKeyRange.prototype.includes = function (key) {
  if (this.lower !== undefined) {
    var c = idbKeyCompare(key, this.lower);
    if (c < 0 || (c === 0 && this.lowerOpen)) return false;
  }
  if (this.upper !== undefined) {
    var c2 = idbKeyCompare(key, this.upper);
    if (c2 > 0 || (c2 === 0 && this.upperOpen)) return false;
  }
  return true;
};
function idbRangeOf(query) {
  if (query === undefined || query === null) return null;
  if (query instanceof IDBKeyRange) return query;
  return IDBKeyRange.only(query);
}

function IDBObjectStore(db, tx, name) {
  this._db = db;
  this._tx = tx;
  this.name = name;
  var store = db._data.stores[name];
  this.keyPath = store ? store.keyPath : null;
  this.autoIncrement = store ? !!store.autoIncrement : false;
  this.indexNames = store
    ? Object.keys(store.indexes || {}) : [];
  this.transaction = tx;
}
IDBObjectStore.prototype._store = function () {
  return this._db._data.stores[this.name];
};
IDBObjectStore.prototype._request = function (fn) {
  var req = new IDBRequest();
  req.source = this;
  req.transaction = this._tx;
  var tx = this._tx;
  if (tx) tx._pending++;
  setTimeout(function () {
    try {
      idbSucceed(req, fn());
    } catch (e) {
      idbFail(req, e);
    }
    if (tx) tx._requestDone();
  }, 0);
  return req;
};
function idbEntries(store) {
  // records: {key, value}; sorted by key
  return store.records.slice().sort(function (a, b) {
    return idbKeyCompare(a.key, b.key);
  });
}
function idbExtractKey(store, value, key) {
  if (key !== undefined) return key;
  if (store.keyPath) {
    var v = value;
    var parts = String(store.keyPath).split('.');
    for (var i = 0; i < parts.length; i++) {
      if (v == null) break;
      v = v[parts[i]];
    }
    if (v !== undefined) return v;
  }
  if (store.autoIncrement) {
    store.nextKey = (store.nextKey || 1);
    return store.nextKey++;
  }
  throw domError('DataError',
    'No key provided and no key path or auto-increment');
}
function idbPut(store, value, key, noOverwrite) {
  var k = idbExtractKey(store, value, key);
  var existing = -1;
  for (var i = 0; i < store.records.length; i++) {
    if (idbKeyCompare(store.records[i].key, k) === 0) {
      existing = i;
      break;
    }
  }
  if (existing !== -1 && noOverwrite) {
    throw domError('ConstraintError', 'Key already exists');
  }
  var stored = idbClone(value);
  if (store.keyPath && stored !== null &&
      typeof stored === 'object' &&
      stored[store.keyPath] === undefined) {
    stored[store.keyPath] = k;
  }
  var record = { key: k, value: stored };
  if (existing !== -1) store.records[existing] = record;
  else store.records.push(record);
  return k;
}
IDBObjectStore.prototype.put = function (value, key) {
  var self = this;
  return this._request(function () {
    var k = idbPut(self._store(), value, key, false);
    idbSave(self._db.name);
    return k;
  });
};
IDBObjectStore.prototype.add = function (value, key) {
  var self = this;
  return this._request(function () {
    var k = idbPut(self._store(), value, key, true);
    idbSave(self._db.name);
    return k;
  });
};
IDBObjectStore.prototype.get = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var entries = idbEntries(self._store());
    for (var i = 0; i < entries.length; i++) {
      if (!range || range.includes(entries[i].key)) {
        return idbClone(entries[i].value);
      }
    }
    return undefined;
  });
};
IDBObjectStore.prototype.getKey = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var entries = idbEntries(self._store());
    for (var i = 0; i < entries.length; i++) {
      if (!range || range.includes(entries[i].key)) {
        return entries[i].key;
      }
    }
    return undefined;
  });
};
IDBObjectStore.prototype.getAll = function (query, count) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var out = [];
    idbEntries(self._store()).forEach(function (e) {
      if (!range || range.includes(e.key)) {
        out.push(idbClone(e.value));
      }
    });
    return count ? out.slice(0, count) : out;
  });
};
IDBObjectStore.prototype.getAllKeys = function (query, count) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var out = [];
    idbEntries(self._store()).forEach(function (e) {
      if (!range || range.includes(e.key)) out.push(e.key);
    });
    return count ? out.slice(0, count) : out;
  });
};
IDBObjectStore.prototype.delete = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var store = self._store();
    store.records = store.records.filter(function (e) {
      return range && !range.includes(e.key);
    });
    idbSave(self._db.name);
    return undefined;
  });
};
IDBObjectStore.prototype.clear = function () {
  var self = this;
  return this._request(function () {
    self._store().records = [];
    idbSave(self._db.name);
    return undefined;
  });
};
IDBObjectStore.prototype.count = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    return self._store().records.filter(function (e) {
      return !range || range.includes(e.key);
    }).length;
  });
};
IDBObjectStore.prototype.createIndex = function (name, keyPath,
                                                 options) {
  var store = this._store();
  store.indexes = store.indexes || {};
  if (store.indexes[name]) {
    throw domError('ConstraintError',
      'Index already exists: ' + name);
  }
  store.indexes[name] = {
    keyPath: keyPath,
    unique: !!(options && options.unique),
    multiEntry: !!(options && options.multiEntry)
  };
  this.indexNames = Object.keys(store.indexes);
  idbSave(this._db.name);
  return new IDBIndex(this._db, this._tx, this.name, name);
};
IDBObjectStore.prototype.deleteIndex = function (name) {
  var store = this._store();
  if (!store.indexes || !store.indexes[name]) {
    throw domError('NotFoundError', 'No such index: ' + name);
  }
  delete store.indexes[name];
  this.indexNames = Object.keys(store.indexes);
  idbSave(this._db.name);
};
IDBObjectStore.prototype.index = function (name) {
  var store = this._store();
  if (!store.indexes || !store.indexes[name]) {
    throw domError('NotFoundError', 'No such index: ' + name);
  }
  return new IDBIndex(this._db, this._tx, this.name, name);
};
IDBObjectStore.prototype.openCursor = function (query,
                                                direction) {
  return idbOpenCursor(this, null, query, direction, false);
};
IDBObjectStore.prototype.openKeyCursor = function (query,
                                                   direction) {
  return idbOpenCursor(this, null, query, direction, true);
};

function IDBIndex(db, tx, storeName, name) {
  this._db = db;
  this._tx = tx;
  this._storeName = storeName;
  this.name = name;
  var store = db._data.stores[storeName];
  var idx = store && store.indexes && store.indexes[name];
  this.keyPath = idx ? idx.keyPath : null;
  this.unique = idx ? !!idx.unique : false;
  this.multiEntry = idx ? !!idx.multiEntry : false;
  this.objectStore = new IDBObjectStore(db, tx, storeName);
}
IDBIndex.prototype._entries = function () {
  var store = this._db._data.stores[this._storeName];
  var keyPath = this.keyPath;
  var out = [];
  store.records.forEach(function (record) {
    var v = record.value;
    var parts = String(keyPath).split('.');
    for (var i = 0; i < parts.length; i++) {
      if (v == null) break;
      v = v[parts[i]];
    }
    if (v !== undefined) {
      out.push({ key: v, primaryKey: record.key,
                 value: record.value });
    }
  });
  out.sort(function (a, b) {
    var c = idbKeyCompare(a.key, b.key);
    return c !== 0 ? c
      : idbKeyCompare(a.primaryKey, b.primaryKey);
  });
  return out;
};
IDBIndex.prototype._request = IDBObjectStore.prototype._request;
IDBIndex.prototype.get = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var entries = self._entries();
    for (var i = 0; i < entries.length; i++) {
      if (!range || range.includes(entries[i].key)) {
        return idbClone(entries[i].value);
      }
    }
    return undefined;
  });
};
IDBIndex.prototype.getKey = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var entries = self._entries();
    for (var i = 0; i < entries.length; i++) {
      if (!range || range.includes(entries[i].key)) {
        return entries[i].primaryKey;
      }
    }
    return undefined;
  });
};
IDBIndex.prototype.getAll = function (query, count) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var out = [];
    self._entries().forEach(function (e) {
      if (!range || range.includes(e.key)) {
        out.push(idbClone(e.value));
      }
    });
    return count ? out.slice(0, count) : out;
  });
};
IDBIndex.prototype.getAllKeys = function (query, count) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    var out = [];
    self._entries().forEach(function (e) {
      if (!range || range.includes(e.key)) {
        out.push(e.primaryKey);
      }
    });
    return count ? out.slice(0, count) : out;
  });
};
IDBIndex.prototype.count = function (query) {
  var self = this;
  return this._request(function () {
    var range = idbRangeOf(query);
    return self._entries().filter(function (e) {
      return !range || range.includes(e.key);
    }).length;
  });
};
IDBIndex.prototype.openCursor = function (query, direction) {
  return idbOpenCursor(this.objectStore, this, query,
                       direction, false);
};
IDBIndex.prototype.openKeyCursor = function (query, direction) {
  return idbOpenCursor(this.objectStore, this, query,
                       direction, true);
};

function idbOpenCursor(storeObj, indexObj, query, direction,
                       keyOnly) {
  var req = new IDBRequest();
  req.source = indexObj || storeObj;
  req.transaction = storeObj._tx;
  var tx = storeObj._tx;
  if (tx) tx._pending++;
  var range = idbRangeOf(query);
  var entries;
  if (indexObj) {
    entries = indexObj._entries().filter(function (e) {
      return !range || range.includes(e.key);
    });
  } else {
    entries = idbEntries(storeObj._store())
      .filter(function (e) {
        return !range || range.includes(e.key);
      })
      .map(function (e) {
        return { key: e.key, primaryKey: e.key,
                 value: e.value };
      });
  }
  if (direction === 'prev' || direction === 'prevunique') {
    entries.reverse();
  }
  var pos = 0;
  function deliver() {
    if (pos >= entries.length) {
      idbSucceed(req, null);
      if (tx) tx._requestDone();
      return;
    }
    var entry = entries[pos];
    var cursor = {
      source: indexObj || storeObj,
      direction: direction || 'next',
      key: entry.key,
      primaryKey: entry.primaryKey,
      value: keyOnly ? undefined : idbClone(entry.value),
      request: req,
      advance: function (count) {
        pos += (count || 1);
        setTimeout(deliver, 0);
      },
      continue: function (key) {
        pos++;
        if (key !== undefined) {
          while (pos < entries.length &&
                 idbKeyCompare(entries[pos].key, key) < 0) {
            pos++;
          }
        }
        setTimeout(deliver, 0);
      },
      continuePrimaryKey: function (key, primaryKey) {
        pos++;
        while (pos < entries.length &&
               (idbKeyCompare(entries[pos].key, key) < 0 ||
                (idbKeyCompare(entries[pos].key, key) === 0 &&
                 idbKeyCompare(entries[pos].primaryKey,
                               primaryKey) < 0))) {
          pos++;
        }
        setTimeout(deliver, 0);
      },
      update: function (value) {
        return storeObj.put(value, entry.primaryKey);
      },
      delete: function () {
        return storeObj.delete(entry.primaryKey);
      }
    };
    req.result = cursor;
    req.readyState = 'done';
    idbFire(req, 'success');
  }
  setTimeout(deliver, 0);
  return req;
}

function IDBTransaction(db, storeNames, mode) {
  this._db = db;
  this.db = db;
  this.mode = mode || 'readonly';
  this.objectStoreNames = storeNames.slice();
  this.error = null;
  this.oncomplete = null;
  this.onabort = null;
  this.onerror = null;
  this._listeners = {};
  this._pending = 0;
  this._finished = false;
  var self = this;
  // Complete on the next tick if no requests were made.
  setTimeout(function () { self._maybeComplete(); }, 0);
}
IDBTransaction.prototype.addEventListener =
  IDBRequest.prototype.addEventListener;
IDBTransaction.prototype.removeEventListener =
  IDBRequest.prototype.removeEventListener;
IDBTransaction.prototype.objectStore = function (name) {
  if (this.objectStoreNames.indexOf(name) === -1 ||
      !this._db._data.stores[name]) {
    throw domError('NotFoundError',
      'No such object store: ' + name);
  }
  return new IDBObjectStore(this._db, this, name);
};
IDBTransaction.prototype._requestDone = function () {
  this._pending--;
  var self = this;
  setTimeout(function () { self._maybeComplete(); }, 0);
};
IDBTransaction.prototype._maybeComplete = function () {
  if (this._finished || this._pending > 0) return;
  this._finished = true;
  idbFire(this, 'complete');
};
IDBTransaction.prototype.abort = function () {
  if (this._finished) return;
  this._finished = true;
  this.error = domError('AbortError', 'Transaction aborted');
  idbFire(this, 'abort');
};
IDBTransaction.prototype.commit = function () {
  var self = this;
  setTimeout(function () { self._maybeComplete(); }, 0);
};

function IDBDatabase(name, data) {
  this.name = name;
  this._data = data;
  this.version = data.version;
  this.objectStoreNames = Object.keys(data.stores);
  this.onversionchange = null;
  this.onclose = null;
  this._listeners = {};
  this._upgradeTx = null;
}
IDBDatabase.prototype.addEventListener =
  IDBRequest.prototype.addEventListener;
IDBDatabase.prototype.removeEventListener =
  IDBRequest.prototype.removeEventListener;
IDBDatabase.prototype.createObjectStore = function (name,
                                                    options) {
  if (this._data.stores[name]) {
    throw domError('ConstraintError',
      'Object store already exists: ' + name);
  }
  options = options || {};
  this._data.stores[name] = {
    keyPath: options.keyPath || null,
    autoIncrement: !!options.autoIncrement,
    nextKey: 1,
    records: [],
    indexes: {}
  };
  this.objectStoreNames = Object.keys(this._data.stores);
  idbSave(this.name);
  return new IDBObjectStore(this, this._upgradeTx, name);
};
IDBDatabase.prototype.deleteObjectStore = function (name) {
  if (!this._data.stores[name]) {
    throw domError('NotFoundError',
      'No such object store: ' + name);
  }
  delete this._data.stores[name];
  this.objectStoreNames = Object.keys(this._data.stores);
  idbSave(this.name);
};
IDBDatabase.prototype.transaction = function (storeNames, mode) {
  var names = Array.isArray(storeNames)
    ? storeNames : [storeNames];
  for (var i = 0; i < names.length; i++) {
    if (!this._data.stores[names[i]]) {
      throw domError('NotFoundError',
        'No such object store: ' + names[i]);
    }
  }
  return new IDBTransaction(this, names, mode);
};
IDBDatabase.prototype.close = function () {};

function IDBOpenDBRequest() {
  IDBRequest.call(this);
  this.onupgradeneeded = null;
  this.onblocked = null;
}
IDBOpenDBRequest.prototype = Object.create(IDBRequest.prototype);

var indexedDB = {
  open: function (name, version) {
    var req = new IDBOpenDBRequest();
    setTimeout(function () {
      var data = idbLoad(name);
      var db = new IDBDatabase(name, data);
      var targetVersion = version === undefined
        ? (data.version || 1) : version;
      if (targetVersion < data.version) {
        idbFail(req, domError('VersionError',
          'Requested version is lower than existing'));
        return;
      }
      req.result = db;
      req.transaction = null;
      if (targetVersion > data.version) {
        var oldVersion = data.version;
        var tx = new IDBTransaction(db,
          Object.keys(data.stores), 'versionchange');
        db._upgradeTx = tx;
        req.transaction = tx;
        var event = { type: 'upgradeneeded', target: req,
          currentTarget: req, oldVersion: oldVersion,
          newVersion: targetVersion,
          preventDefault: function () {},
          stopPropagation: function () {} };
        try {
          if (typeof req.onupgradeneeded === 'function') {
            req.onupgradeneeded.call(req, event);
          }
          var list = req._listeners.upgradeneeded || [];
          list.slice().forEach(function (fn) {
            fn.call(req, event);
          });
        } catch (e) {
          idbFail(req, e);
          return;
        }
        data.version = targetVersion;
        db.version = targetVersion;
        db.objectStoreNames = Object.keys(data.stores);
        idbSave(name);
        db._upgradeTx = null;
        req.transaction = null;
      }
      idbSucceed(req, db);
    }, 0);
    return req;
  },
  deleteDatabase: function (name) {
    var req = new IDBOpenDBRequest();
    setTimeout(function () {
      delete idbMemory[name];
      try {
        localStorage.removeItem('__idb__:' + name);
      } catch (e) {}
      idbSucceed(req, undefined);
    }, 0);
    return req;
  },
  databases: function () {
    var names = Object.keys(idbMemory);
    return Promise.resolve(names.map(function (name) {
      return { name: name, version: idbMemory[name].version };
    }));
  },
  cmp: function (a, b) { return idbKeyCompare(a, b); }
};
def('indexedDB', indexedDB);
def('IDBKeyRange', IDBKeyRange);
def('IDBRequest', IDBRequest);
def('IDBOpenDBRequest', IDBOpenDBRequest);
def('IDBDatabase', IDBDatabase);
def('IDBObjectStore', IDBObjectStore);
def('IDBIndex', IDBIndex);
def('IDBTransaction', IDBTransaction);
def('IDBCursor', function IDBCursor() {});
def('IDBCursorWithValue', function IDBCursorWithValue() {});
def('IDBFactory', function IDBFactory() {});

// ---------------- MessageChannel / BroadcastChannel ---------
function MessagePort() {
  this._peer = null;
  this._queue = [];
  this._started = false;
  this.onmessage = null;
  this.onmessageerror = null;
  this._listeners = {};
}
MessagePort.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || [])
    .push(fn);
  if (type === 'message') this.start();
};
MessagePort.prototype.removeEventListener = function (type, fn) {
  var list = this._listeners[type] || [];
  var i = list.indexOf(fn);
  if (i !== -1) list.splice(i, 1);
};
MessagePort.prototype.postMessage = function (data) {
  if (!this._peer) return;
  var peer = this._peer;
  var cloned = cloneForMessage(data);
  setTimeout(function () { peer._deliver(cloned); }, 0);
};
MessagePort.prototype._deliver = function (data) {
  if (!this._started && !this.onmessage &&
      !(this._listeners.message &&
        this._listeners.message.length)) {
    this._queue.push(data);
    return;
  }
  fireMessage(this, data);
};
MessagePort.prototype.start = function () {
  this._started = true;
  var queued = this._queue;
  this._queue = [];
  var self = this;
  queued.forEach(function (data) {
    setTimeout(function () { fireMessage(self, data); }, 0);
  });
};
MessagePort.prototype.close = function () {
  this._peer = null;
};
function cloneForMessage(data) {
  if (data === null || typeof data !== 'object') return data;
  try {
    return JSON.parse(JSON.stringify(data));
  } catch (e) {
    return data;
  }
}
function fireMessage(target, data) {
  var event;
  try {
    event = new MessageEvent('message', { data: data });
  } catch (e) {
    event = { type: 'message', data: data, target: target };
  }
  if (typeof target.onmessage === 'function') {
    target.onmessage.call(target, event);
  }
  var list = (target._listeners &&
              target._listeners.message) || [];
  list.slice().forEach(function (fn) {
    fn.call(target, event);
  });
}
function MessageChannel() {
  this.port1 = new MessagePort();
  this.port2 = new MessagePort();
  this.port1._peer = this.port2;
  this.port2._peer = this.port1;
}
def('MessageChannel', MessageChannel);
def('MessagePort', MessagePort);

var broadcastChannels = {};
function BroadcastChannel(name) {
  this.name = String(name);
  this.onmessage = null;
  this.onmessageerror = null;
  this._listeners = {};
  this._closed = false;
  (broadcastChannels[this.name] =
    broadcastChannels[this.name] || []).push(this);
}
BroadcastChannel.prototype.addEventListener =
  MessagePort.prototype.addEventListener;
BroadcastChannel.prototype.removeEventListener =
  MessagePort.prototype.removeEventListener;
BroadcastChannel.prototype.postMessage = function (data) {
  if (this._closed) {
    throw domError('InvalidStateError', 'Channel is closed');
  }
  var self = this;
  var cloned = cloneForMessage(data);
  (broadcastChannels[this.name] || []).forEach(function (ch) {
    if (ch !== self && !ch._closed) {
      setTimeout(function () { fireMessage(ch, cloned); }, 0);
    }
  });
};
BroadcastChannel.prototype.close = function () {
  this._closed = true;
  var list = broadcastChannels[this.name] || [];
  var i = list.indexOf(this);
  if (i !== -1) list.splice(i, 1);
};
def('BroadcastChannel', BroadcastChannel);

// ---------------- Workers ----------------
// Same-thread closure workers: the script runs with a
// worker-like global facade (self/postMessage/onmessage/
// importScripts/fetch/setTimeout...). Blob and data: URLs.
var blobUrlRegistry = {};
if (typeof URL !== 'undefined' && URL.createObjectURL) {
  var origCreateObjectURL = URL.createObjectURL;
  URL.createObjectURL = function (blob) {
    var url = origCreateObjectURL.call(URL, blob);
    blobUrlRegistry[url] = blob;
    return url;
  };
  var origRevokeObjectURL = URL.revokeObjectURL;
  if (origRevokeObjectURL) {
    URL.revokeObjectURL = function (url) {
      delete blobUrlRegistry[url];
      return origRevokeObjectURL.call(URL, url);
    };
  }
}
function workerScriptText(url) {
  url = String(url);
  if (url.slice(0, 5) === 'data:') {
    var comma = url.indexOf(',');
    var meta = url.slice(5, comma);
    var body = url.slice(comma + 1);
    if (/;base64$/.test(meta)) return atob(body);
    return decodeURIComponent(body);
  }
  var blob = blobUrlRegistry[url];
  if (blob) {
    if (typeof blob.text === 'function') return blob.text();
    return Promise.resolve('');
  }
  return Promise.reject(new Error(
    'Worker script URL not supported (blob:/data: only): ' +
    url));
}
function Worker(url, options) {
  this.onmessage = null;
  this.onmessageerror = null;
  this.onerror = null;
  this._listeners = {};
  this._terminated = false;
  this._queue = [];
  this._ready = false;
  this._scope = null;
  var self = this;
  Promise.resolve(workerScriptText(url)).then(function (code) {
    if (self._terminated) return;
    var scope = {
      self: null,
      onmessage: null,
      postMessage: function (data) {
        if (self._terminated) return;
        var cloned = cloneForMessage(data);
        setTimeout(function () {
          fireMessage(self, cloned);
        }, 0);
      },
      importScripts: function () {
        throw new Error(
          'importScripts is not supported in LenaOS workers');
      },
      close: function () { self.terminate(); },
      addEventListener: function (type, fn) {
        if (type === 'message') scope.onmessage = fn;
      },
      removeEventListener: function () {},
      setTimeout: setTimeout,
      clearTimeout: clearTimeout,
      setInterval: setInterval,
      clearInterval: clearInterval,
      console: console,
      fetch: typeof fetch !== 'undefined' ? fetch : undefined,
      navigator: { userAgent: navigator.userAgent,
                   language: navigator.language },
      location: { href: String(url) }
    };
    scope.self = scope;
    scope.globalThis = scope;
    self._scope = scope;
    try {
      var fn = new Function('self', 'postMessage',
        'onmessage', 'importScripts', 'close', 'console',
        'setTimeout', 'clearTimeout', 'setInterval',
        'clearInterval', 'fetch', 'navigator', 'location',
        'addEventListener',
        code + '\n;return (typeof onmessage !== "undefined" ' +
        '? onmessage : null);');
      var handler = fn(scope, scope.postMessage, null,
        scope.importScripts, scope.close, console,
        setTimeout, clearTimeout, setInterval, clearInterval,
        scope.fetch, scope.navigator, scope.location,
        scope.addEventListener);
      if (typeof handler === 'function' && !scope.onmessage) {
        scope.onmessage = handler;
      }
    } catch (e) {
      self._fireError(e);
      return;
    }
    self._ready = true;
    var queued = self._queue;
    self._queue = [];
    queued.forEach(function (data) {
      self._deliver(data);
    });
  }, function (e) { self._fireError(e); });
}
Worker.prototype.addEventListener =
  MessagePort.prototype.addEventListener;
Worker.prototype.removeEventListener =
  MessagePort.prototype.removeEventListener;
Worker.prototype._fireError = function (e) {
  var event = { type: 'error',
                message: e && e.message || String(e),
                error: e, target: this };
  if (typeof this.onerror === 'function') {
    this.onerror.call(this, event);
  }
  var list = this._listeners.error || [];
  var self = this;
  list.slice().forEach(function (fn) {
    fn.call(self, event);
  });
};
Worker.prototype._deliver = function (data) {
  var scope = this._scope;
  if (!scope || this._terminated) return;
  var cloned = cloneForMessage(data);
  setTimeout(function () {
    if (typeof scope.onmessage === 'function') {
      var event;
      try {
        event = new MessageEvent('message', { data: cloned });
      } catch (e) {
        event = { type: 'message', data: cloned };
      }
      scope.onmessage.call(scope, event);
    }
  }, 0);
};
Worker.prototype.postMessage = function (data) {
  if (this._terminated) return;
  if (!this._ready) {
    this._queue.push(data);
    return;
  }
  this._deliver(data);
};
Worker.prototype.terminate = function () {
  this._terminated = true;
  this._queue = [];
};
def('Worker', Worker);
function SharedWorker(url, options) {
  this.port = new MessagePort();
  this.onerror = null;
  this._worker = new Worker(url, options);
  var worker = this._worker;
  var port = this.port;
  port._peer = {
    _deliver: function (data) { worker.postMessage(data); }
  };
  worker.onmessage = function (event) {
    fireMessage(port, event.data);
  };
}
def('SharedWorker', SharedWorker);

// ---------------- Service workers ----------------
// Registration lifecycle only: the worker script is not
// executed and fetches are not intercepted. controller
// stays null so pages do not wait on a controlling worker.
var swRegistrations = {};
function makeServiceWorker(scope) {
  return {
    scriptURL: scope,
    state: 'activated',
    onstatechange: null,
    postMessage: function () {},
    addEventListener: function () {},
    removeEventListener: function () {}
  };
}
function makeRegistration(scope) {
  var worker = makeServiceWorker(scope);
  return {
    scope: scope,
    active: worker,
    installing: null,
    waiting: null,
    updateViaCache: 'imports',
    onupdatefound: null,
    _listeners: {},
    addEventListener: function (type, fn) {
      (this._listeners[type] = this._listeners[type] || [])
        .push(fn);
    },
    removeEventListener: function () {},
    update: function () { return Promise.resolve(undefined); },
    unregister: function () {
      delete swRegistrations[scope];
      return Promise.resolve(true);
    },
    showNotification: function () {
      return Promise.resolve(undefined);
    },
    getNotifications: function () {
      return Promise.resolve([]);
    }
  };
}
var serviceWorkerContainer = {
  controller: null,
  _listeners: {},
  onmessage: null,
  oncontrollerchange: null,
  register: function (scriptURL, options) {
    var scope = (options && options.scope) ||
      String(scriptURL).replace(/[^/]*$/, '');
    if (!swRegistrations[scope]) {
      swRegistrations[scope] = makeRegistration(scope);
    }
    return Promise.resolve(swRegistrations[scope]);
  },
  getRegistration: function (scope) {
    var keys = Object.keys(swRegistrations);
    return Promise.resolve(
      keys.length ? swRegistrations[keys[0]] : undefined);
  },
  getRegistrations: function () {
    return Promise.resolve(Object.keys(swRegistrations)
      .map(function (k) { return swRegistrations[k]; }));
  },
  addEventListener: function (type, fn) {
    (this._listeners[type] = this._listeners[type] || [])
      .push(fn);
  },
  removeEventListener: function () {},
  startMessages: function () {}
};
Object.defineProperty(serviceWorkerContainer, 'ready', {
  get: function () {
    var keys = Object.keys(swRegistrations);
    return Promise.resolve(keys.length
      ? swRegistrations[keys[0]]
      : makeRegistration('/'));
  }
});
if (typeof navigator !== 'undefined' &&
    !('serviceWorker' in navigator)) {
  navigator.serviceWorker = serviceWorkerContainer;
}
def('ServiceWorkerContainer',
    function ServiceWorkerContainer() {});
def('ServiceWorkerRegistration',
    function ServiceWorkerRegistration() {});
def('ServiceWorker', function ServiceWorker() {});

// ---------------- WebRTC (same-page loopback) ----------------
var rtcPeers = {};
var rtcSeq = 0;
function RTCSessionDescription(init) {
  this.type = init && init.type;
  this.sdp = init && init.sdp;
}
RTCSessionDescription.prototype.toJSON = function () {
  return { type: this.type, sdp: this.sdp };
};
function RTCIceCandidate(init) {
  this.candidate = init && init.candidate;
  this.sdpMid = init && init.sdpMid;
  this.sdpMLineIndex = init && init.sdpMLineIndex;
}
RTCIceCandidate.prototype.toJSON = function () {
  return { candidate: this.candidate, sdpMid: this.sdpMid,
           sdpMLineIndex: this.sdpMLineIndex };
};
function RTCDataChannel(label, peer) {
  this.label = label;
  this.readyState = 'connecting';
  this.bufferedAmount = 0;
  this.binaryType = 'blob';
  this.onopen = null;
  this.onmessage = null;
  this.onclose = null;
  this.onerror = null;
  this._listeners = {};
  this._peerChannel = null;
  this._peer = peer;
}
RTCDataChannel.prototype.addEventListener =
  MessagePort.prototype.addEventListener;
RTCDataChannel.prototype.removeEventListener =
  MessagePort.prototype.removeEventListener;
RTCDataChannel.prototype.send = function (data) {
  if (this.readyState !== 'open') {
    throw domError('InvalidStateError',
      'RTCDataChannel is not open');
  }
  var peer = this._peerChannel;
  if (peer) {
    var cloned = cloneForMessage(data);
    setTimeout(function () { fireMessage(peer, cloned); }, 0);
  }
};
RTCDataChannel.prototype.close = function () {
  this.readyState = 'closed';
  if (typeof this.onclose === 'function') {
    this.onclose.call(this, { type: 'close', target: this });
  }
};
function RTCPeerConnection(config) {
  this._id = 'pc' + (++rtcSeq);
  rtcPeers[this._id] = this;
  this.signalingState = 'stable';
  this.connectionState = 'new';
  this.iceConnectionState = 'new';
  this.iceGatheringState = 'new';
  this.localDescription = null;
  this.remoteDescription = null;
  this.ondatachannel = null;
  this.onicecandidate = null;
  this.onconnectionstatechange = null;
  this.onsignalingstatechange = null;
  this.oniceconnectionstatechange = null;
  this.ontrack = null;
  this._listeners = {};
  this._channels = [];
  this._remote = null;
  this._config = config || {};
}
RTCPeerConnection.prototype.addEventListener =
  MessagePort.prototype.addEventListener;
RTCPeerConnection.prototype.removeEventListener =
  MessagePort.prototype.removeEventListener;
RTCPeerConnection.prototype._fire = function (type) {
  var handler = this['on' + type];
  var event = { type: type, target: this };
  if (typeof handler === 'function') {
    handler.call(this, event);
  }
  var list = this._listeners[type] || [];
  var self = this;
  list.slice().forEach(function (fn) {
    fn.call(self, event);
  });
};
RTCPeerConnection.prototype.createDataChannel = function (label) {
  var channel = new RTCDataChannel(String(label), this);
  this._channels.push(channel);
  return channel;
};
RTCPeerConnection.prototype.createOffer = function () {
  var sdp = 'v=0\r\no=- ' + this._id + ' 0 IN IP4 127.0.0.1\r\n' +
    's=-\r\nt=0 0\r\na=group:BUNDLE 0\r\n' +
    'm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n' +
    'a=mid:0\r\na=sctp-port:5000\r\n';
  return Promise.resolve(
    new RTCSessionDescription({ type: 'offer', sdp: sdp }));
};
RTCPeerConnection.prototype.createAnswer = function () {
  var sdp = 'v=0\r\no=- ' + this._id + ' 0 IN IP4 127.0.0.1\r\n' +
    's=-\r\nt=0 0\r\na=group:BUNDLE 0\r\n' +
    'm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n' +
    'a=mid:0\r\na=sctp-port:5000\r\n';
  return Promise.resolve(
    new RTCSessionDescription({ type: 'answer', sdp: sdp }));
};
RTCPeerConnection.prototype.setLocalDescription = function (desc) {
  this.localDescription = desc;
  this.signalingState = desc.type === 'offer'
    ? 'have-local-offer' : 'stable';
  this._fire('signalingstatechange');
  this._maybeConnect();
  return Promise.resolve(undefined);
};
RTCPeerConnection.prototype.setRemoteDescription = function (desc) {
  this.remoteDescription = desc;
  var m = /o=- (pc\d+) /.exec(desc.sdp || '');
  if (m && rtcPeers[m[1]] && rtcPeers[m[1]] !== this) {
    this._remote = rtcPeers[m[1]];
    this._remote._remote = this;
  }
  this.signalingState = desc.type === 'offer'
    ? 'have-remote-offer' : 'stable';
  this._fire('signalingstatechange');
  this._maybeConnect();
  return Promise.resolve(undefined);
};
RTCPeerConnection.prototype._maybeConnect = function () {
  var remote = this._remote;
  if (!remote || this.connectionState === 'connected') return;
  if (!this.localDescription || !this.remoteDescription) return;
  if (!remote.localDescription || !remote.remoteDescription) {
    return;
  }
  var self = this;
  setTimeout(function () {
    [self, remote].forEach(function (pc) {
      pc.connectionState = 'connected';
      pc.iceConnectionState = 'connected';
      pc.iceGatheringState = 'complete';
      pc._fire('connectionstatechange');
      pc._fire('iceconnectionstatechange');
    });
    // Pair data channels: channels created on either side get
    // a counterpart delivered via ondatachannel on the other.
    self._channels.forEach(function (ch) {
      if (ch._peerChannel) return;
      var counterpart = new RTCDataChannel(ch.label, remote);
      counterpart.readyState = 'open';
      ch._peerChannel = counterpart;
      counterpart._peerChannel = ch;
      ch.readyState = 'open';
      if (typeof remote.ondatachannel === 'function') {
        remote.ondatachannel.call(remote,
          { type: 'datachannel', channel: counterpart,
            target: remote });
      }
      if (typeof ch.onopen === 'function') {
        ch.onopen.call(ch, { type: 'open', target: ch });
      }
    });
    remote._channels.forEach(function (ch) {
      if (ch._peerChannel) return;
      var counterpart = new RTCDataChannel(ch.label, self);
      counterpart.readyState = 'open';
      ch._peerChannel = counterpart;
      counterpart._peerChannel = ch;
      ch.readyState = 'open';
      if (typeof self.ondatachannel === 'function') {
        self.ondatachannel.call(self,
          { type: 'datachannel', channel: counterpart,
            target: self });
      }
      if (typeof ch.onopen === 'function') {
        ch.onopen.call(ch, { type: 'open', target: ch });
      }
    });
  }, 0);
};
RTCPeerConnection.prototype.addIceCandidate = function () {
  return Promise.resolve(undefined);
};
RTCPeerConnection.prototype.addTrack = function (track) {
  return { track: track, replaceTrack: function () {
    return Promise.resolve(undefined);
  } };
};
RTCPeerConnection.prototype.getSenders = function () {
  return [];
};
RTCPeerConnection.prototype.getReceivers = function () {
  return [];
};
RTCPeerConnection.prototype.getTransceivers = function () {
  return [];
};
RTCPeerConnection.prototype.getStats = function () {
  return Promise.resolve(new Map());
};
RTCPeerConnection.prototype.close = function () {
  this.connectionState = 'closed';
  this.iceConnectionState = 'closed';
  this.signalingState = 'closed';
  delete rtcPeers[this._id];
};
RTCPeerConnection.prototype.restartIce = function () {};
RTCPeerConnection.prototype.setConfiguration = function () {};
def('RTCPeerConnection', RTCPeerConnection);
def('RTCSessionDescription', RTCSessionDescription);
def('RTCIceCandidate', RTCIceCandidate);
def('RTCDataChannel', RTCDataChannel);

// ---------------- WebXR (presence only) ----------------
var xrSystem = {
  isSessionSupported: function () {
    return Promise.resolve(false);
  },
  requestSession: function () {
    return Promise.reject(domError('NotSupportedError',
      'WebXR sessions are not supported on this device'));
  },
  addEventListener: function () {},
  removeEventListener: function () {}
};
if (typeof navigator !== 'undefined' && !('xr' in navigator)) {
  navigator.xr = xrSystem;
}
def('XRSystem', function XRSystem() {});
def('XRSession', function XRSession() {});

// ---------------- WebAssembly ----------------
var wasmPrim = G.__lenaosWasm;
if (wasmPrim) {
  delete G.__lenaosWasm;
  function CompileError(message) {
    this.message = message || '';
    this.name = 'CompileError';
  }
  CompileError.prototype = Object.create(Error.prototype);
  function LinkError(message) {
    this.message = message || '';
    this.name = 'LinkError';
  }
  LinkError.prototype = Object.create(Error.prototype);
  function RuntimeError(message) {
    this.message = message || '';
    this.name = 'RuntimeError';
  }
  RuntimeError.prototype = Object.create(Error.prototype);

  function WasmModule(bytes) {
    var info = wasmPrim.compile(bytes);
    this._id = info.id;
    this._exports = info.exports;
    this._imports = info.imports;
  }
  WasmModule.exports = function (module) {
    return module._exports.map(function (e) {
      return { name: e.name, kind: e.kind };
    });
  };
  WasmModule.imports = function (module) {
    return module._imports.map(function (i) {
      return { module: i.module, name: i.name, kind: i.kind };
    });
  };
  WasmModule.customSections = function () { return []; };

  function WasmMemory(descriptor) {
    descriptor = descriptor || {};
    this._initial = descriptor.initial || 0;
    this._maximum = descriptor.maximum;
    this._buffer = new ArrayBuffer(this._initial * 65536);
    this._instanceId = null;
    this._exportName = null;
  }
  Object.defineProperty(WasmMemory.prototype, 'buffer', {
    get: function () {
      if (this._instanceId !== null) {
        // Copy of the live memory (writes do not write back;
        // documented remainder).
        var bytes = wasmPrim.memoryBytes(this._instanceId,
                                         this._exportName);
        return bytes.buffer;
      }
      return this._buffer;
    }
  });
  WasmMemory.prototype.grow = function (delta) {
    if (this._instanceId !== null) {
      var old = wasmPrim.memoryGrow(this._instanceId,
                                    this._exportName, delta);
      if (old < 0) {
        throw new RangeError('Memory grow failed');
      }
      return old;
    }
    var oldPages = this._buffer.byteLength / 65536;
    var newPages = oldPages + delta;
    if (this._maximum !== undefined &&
        newPages > this._maximum) {
      throw new RangeError('Memory grow failed');
    }
    this._buffer = new ArrayBuffer(newPages * 65536);
    return oldPages;
  };

  function WasmTable(descriptor) {
    descriptor = descriptor || {};
    this._length = descriptor.initial || 0;
    this._instanceId = null;
    this._exportName = null;
    this._items = [];
  }
  Object.defineProperty(WasmTable.prototype, 'length', {
    get: function () {
      if (this._instanceId !== null) {
        return wasmPrim.tableInfo(this._instanceId,
                                  this._exportName).length;
      }
      return this._length;
    }
  });
  WasmTable.prototype.get = function (index) {
    if (this._instanceId !== null) {
      var info = wasmPrim.tableInfo(this._instanceId,
                                    this._exportName);
      var funcIdx = info.funcs[index];
      if (funcIdx === undefined || funcIdx < 0) return null;
      var instanceId = this._instanceId;
      return function () {
        var results = wasmPrim.callIndex(instanceId, funcIdx,
          Array.prototype.slice.call(arguments));
        return results.length === 0 ? undefined
          : results.length === 1 ? results[0] : results;
      };
    }
    return this._items[index] || null;
  };
  WasmTable.prototype.set = function (index, value) {
    this._items[index] = value;
  };
  WasmTable.prototype.grow = function (delta) {
    var old = this.length;
    this._length = old + delta;
    return old;
  };

  function WasmGlobal(descriptor, value) {
    descriptor = descriptor || {};
    this._value = value;
    this._instanceId = null;
    this._exportName = null;
    this.mutable = !!descriptor.mutable;
  }
  Object.defineProperty(WasmGlobal.prototype, 'value', {
    get: function () {
      if (this._instanceId !== null) {
        return wasmPrim.globalGet(this._instanceId,
                                  this._exportName);
      }
      return this._value;
    },
    set: function (v) {
      if (this._instanceId !== null) {
        wasmPrim.globalSet(this._instanceId, this._exportName,
                           v);
      } else {
        this._value = v;
      }
    }
  });
  WasmGlobal.prototype.valueOf = function () {
    return this.value;
  };

  function WasmInstance(module, imports) {
    imports = imports || {};
    var importFns = [];
    var importGlobals = [];
    module._imports.forEach(function (imp) {
      var ns = imports[imp.module] || {};
      var value = ns[imp.name];
      if (imp.kind === 'function') {
        if (typeof value !== 'function') {
          throw new LinkError(
            'Import ' + imp.module + '.' + imp.name +
            ' is not a function');
        }
        importFns.push(value);
      } else if (imp.kind === 'global') {
        importGlobals.push(
          value instanceof WasmGlobal ? value.value : value);
      } else {
        throw new LinkError(
          'Imported ' + imp.kind + 's are not supported: ' +
          imp.module + '.' + imp.name);
      }
    });
    var instanceId = wasmPrim.instantiate(module._id,
      importFns, importGlobals);
    this._id = instanceId;
    var exports = {};
    module._exports.forEach(function (exp) {
      if (exp.kind === 'function') {
        exports[exp.name] = function () {
          var results = wasmPrim.call(instanceId, exp.name,
            Array.prototype.slice.call(arguments));
          return results.length === 0 ? undefined
            : results.length === 1 ? results[0] : results;
        };
      } else if (exp.kind === 'memory') {
        var mem = new WasmMemory({});
        mem._instanceId = instanceId;
        mem._exportName = exp.name;
        exports[exp.name] = mem;
      } else if (exp.kind === 'global') {
        var glob = new WasmGlobal({ mutable: true });
        glob._instanceId = instanceId;
        glob._exportName = exp.name;
        exports[exp.name] = glob;
      } else if (exp.kind === 'table') {
        var table = new WasmTable({});
        table._instanceId = instanceId;
        table._exportName = exp.name;
        exports[exp.name] = table;
      }
    });
    this.exports = exports;
  }

  function bytesFrom(source) {
    if (source instanceof ArrayBuffer) {
      return new Uint8Array(source);
    }
    return source;
  }
  var WebAssembly = {
    Module: WasmModule,
    Instance: WasmInstance,
    Memory: WasmMemory,
    Table: WasmTable,
    Global: WasmGlobal,
    CompileError: CompileError,
    LinkError: LinkError,
    RuntimeError: RuntimeError,
    compile: function (source) {
      return Promise.resolve().then(function () {
        return new WasmModule(bytesFrom(source));
      });
    },
    validate: function (source) {
      try {
        return wasmPrim.validate(bytesFrom(source));
      } catch (e) {
        return false;
      }
    },
    instantiate: function (source, imports) {
      return Promise.resolve().then(function () {
        if (source instanceof WasmModule) {
          return new WasmInstance(source, imports);
        }
        var module = new WasmModule(bytesFrom(source));
        return { module: module,
                 instance: new WasmInstance(module, imports) };
      });
    },
    compileStreaming: function (source) {
      return Promise.resolve(source).then(function (response) {
        return response.arrayBuffer();
      }).then(function (buffer) {
        return new WasmModule(new Uint8Array(buffer));
      });
    },
    instantiateStreaming: function (source, imports) {
      return Promise.resolve(source).then(function (response) {
        return response.arrayBuffer();
      }).then(function (buffer) {
        return WebAssembly.instantiate(
          new Uint8Array(buffer), imports);
      });
    }
  };
  def('WebAssembly', WebAssembly);
}

// ---------------- SVG DOM helpers ----------------
// Geometry from attributes (the rasteriser already draws
// these shapes; this exposes the DOM geometry surface).
function svgNum(el, name, fallback) {
  var v = parseFloat(el.getAttribute && el.getAttribute(name));
  return isNaN(v) ? (fallback || 0) : v;
}
function svgBBox(el) {
  var tag = (el.tagName || '').toLowerCase();
  switch (tag) {
    case 'rect': case 'image': case 'foreignobject':
      return { x: svgNum(el, 'x'), y: svgNum(el, 'y'),
               width: svgNum(el, 'width'),
               height: svgNum(el, 'height') };
    case 'circle': {
      var r = svgNum(el, 'r');
      return { x: svgNum(el, 'cx') - r,
               y: svgNum(el, 'cy') - r,
               width: 2 * r, height: 2 * r };
    }
    case 'ellipse': {
      var rx = svgNum(el, 'rx'), ry = svgNum(el, 'ry');
      return { x: svgNum(el, 'cx') - rx,
               y: svgNum(el, 'cy') - ry,
               width: 2 * rx, height: 2 * ry };
    }
    case 'line': {
      var x1 = svgNum(el, 'x1'), x2 = svgNum(el, 'x2');
      var y1 = svgNum(el, 'y1'), y2 = svgNum(el, 'y2');
      return { x: Math.min(x1, x2), y: Math.min(y1, y2),
               width: Math.abs(x2 - x1),
               height: Math.abs(y2 - y1) };
    }
    case 'polyline': case 'polygon': {
      var nums = (el.getAttribute('points') || '')
        .split(/[\s,]+/).filter(Boolean).map(Number);
      return pointsBBox(nums);
    }
    case 'path': {
      var d = el.getAttribute('d') || '';
      var coords = d.match(/-?\d*\.?\d+(?:e[-+]?\d+)?/gi) || [];
      return pointsBBox(coords.map(Number));
    }
    case 'text': case 'tspan': {
      var text = el.textContent || '';
      return { x: svgNum(el, 'x'), y: svgNum(el, 'y') - 12,
               width: text.length * 7, height: 14 };
    }
    case 'svg': {
      var vb = (el.getAttribute('viewBox') || '')
        .split(/[\s,]+/).filter(Boolean).map(Number);
      if (vb.length === 4) {
        return { x: vb[0], y: vb[1], width: vb[2],
                 height: vb[3] };
      }
      return { x: 0, y: 0, width: svgNum(el, 'width'),
               height: svgNum(el, 'height') };
    }
    default: {
      // Container: union of child bboxes.
      var box = null;
      var children = el.children || [];
      for (var i = 0; i < children.length; i++) {
        var childBox = svgBBox(children[i]);
        if (!box) { box = childBox; continue; }
        var x2 = Math.max(box.x + box.width,
                          childBox.x + childBox.width);
        var y2 = Math.max(box.y + box.height,
                          childBox.y + childBox.height);
        box.x = Math.min(box.x, childBox.x);
        box.y = Math.min(box.y, childBox.y);
        box.width = x2 - box.x;
        box.height = y2 - box.y;
      }
      return box || { x: 0, y: 0, width: 0, height: 0 };
    }
  }
}
function pointsBBox(nums) {
  if (nums.length < 2) {
    return { x: 0, y: 0, width: 0, height: 0 };
  }
  var minX = Infinity, maxX = -Infinity;
  var minY = Infinity, maxY = -Infinity;
  for (var i = 0; i + 1 < nums.length; i += 2) {
    minX = Math.min(minX, nums[i]);
    maxX = Math.max(maxX, nums[i]);
    minY = Math.min(minY, nums[i + 1]);
    maxY = Math.max(maxY, nums[i + 1]);
  }
  return { x: minX, y: minY, width: maxX - minX,
           height: maxY - minY };
}
G.__lenaosSvgBBox = svgBBox;
if (typeof Element !== 'undefined' && Element.prototype) {
  if (!Element.prototype.getBBox) {
    Element.prototype.getBBox = function () {
      return svgBBox(this);
    };
  }
  if (!Element.prototype.getCTM) {
    Element.prototype.getCTM = function () {
      return { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
    };
    Element.prototype.getScreenCTM =
      Element.prototype.getCTM;
  }
  if (!Element.prototype.getTotalLength) {
    Element.prototype.getTotalLength = function () {
      var box = svgBBox(this);
      return 2 * (box.width + box.height);
    };
    Element.prototype.getPointAtLength = function (distance) {
      var box = svgBBox(this);
      return { x: box.x + Math.min(distance, box.width),
               y: box.y };
    };
  }
}

// ---------------- Editing helpers ----------------
// execCommand/queryCommand* are native; these fill the
// remaining surface editors probe for.
if (typeof document !== 'undefined') {
  // document is defined after the prelude in page contexts;
  // the helpers below attach lazily via getters on window.
}
def('InputEvent', typeof InputEvent !== 'undefined'
  ? InputEvent : function InputEvent(type, init) {
      this.type = type;
      this.data = init && init.data;
      this.inputType = init && init.inputType;
    });

})();
