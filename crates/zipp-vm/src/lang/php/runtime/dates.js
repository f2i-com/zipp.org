/* ZIPP PHP runtime - date text (`strtotime`, `new DateTime`, `modify`), date arithmetic, DateInterval and
 * DatePeriod. A wall time here is [year, month, day, hour, minute, second]; a timestamp is in seconds. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const offsetAt = function (tz, ts) { return rt._resolveTzOffsetSec(tz, ts); };

    // ---- Wall times and timestamps ----
    // Days from 1970-01-01. The month and day may be out of range.
    function dayNumber(y, m, d) {
        const date = new Date(0);
        date.setUTCFullYear(y, m - 1, d);
        return Math.round(date.getTime() / 86400000);
    }
    function toWall(ts, tz) {
        const d = new Date((ts + offsetAt(tz, ts)) * 1000);
        return [d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds()];
    }
    function daysIn(y, m) { return dayNumber(y, m + 1, 1) - dayNumber(y, m, 1); }
    // A time that the clocks skip moves on by the skipped time. One that they repeat is the one with the
    // offset in force at the timestamp `from`, or the first of the two if `from` is null.
    function toStamp(w, tz, from) {
        const local = dayNumber(w[0], w[1], w[2]) * 86400 + w[3] * 3600 + w[4] * 60 + w[5];
        const before = offsetAt(tz, local - 86400), after = offsetAt(tz, local + 86400);
        if (before === after) return local - before;
        const first = local - before, second = local - after;
        const isSecond = offsetAt(tz, second) === after;
        if (offsetAt(tz, first) === before && !(isSecond && from !== null && offsetAt(tz, from) === after)) return first;
        return isSecond ? second : first;
    }
    rt._isZone = function (name) {
        if (/^(utc|gmt)$/i.test(name)) return true;
        if (!/^[a-z][a-z0-9_+/-]*$/i.test(name)) return false;
        try { new Intl.DateTimeFormat("en-US", { timeZone: name }); } catch (_) { return false; }
        return true;
    };

    // ---- Date text ----
    const MONTHS = { jan: 1, feb: 2, mar: 3, apr: 4, may: 5, jun: 6, jul: 7, aug: 8, sep: 9, sept: 9, oct: 10, nov: 11, dec: 12,
        january: 1, february: 2, march: 3, april: 4, june: 6, july: 7, august: 8, september: 9, october: 10, november: 11, december: 12 };
    const DAYS = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
    const COUNTS = { first: 1, second: 2, third: 3, fourth: 4, fifth: 5, sixth: 6, seventh: 7, eighth: 8, ninth: 9, tenth: 10,
        eleventh: 11, twelfth: 12, next: 1, last: -1, previous: -1, "this": 0 };
    // Offsets of zone abbreviations in hours.
    const ZONES = { utc: 0, gmt: 0, z: 0, wet: 0, west: 1, bst: 1, cet: 1, cest: 2, eet: 2, eest: 3, msk: 3, ist: 5.5, jst: 9,
        est: -5, edt: -4, cst: -6, cdt: -5, mst: -7, mdt: -6, pst: -8, pdt: -7, akst: -9, akdt: -8, hst: -10,
        awst: 8, acst: 9.5, acdt: 10.5, aest: 10, aedt: 11, nzst: 12, nzdt: 13 };
    const mon = "(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)";
    const wday = "((?:sun|mon|tues|wednes|thurs|fri|satur)days?|sun|mon|tue|wed|thu|fri|sat)\\b";
    const count = "(first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|eleventh|twelfth|next|last|previous|this)";
    const unit = "(milliseconds?|msecs?|ms|microseconds?|usecs?|seconds?|secs?|minutes?|mins?|hours?|days?|weeks?|fortnights?|forthnights?|months?|years?|weekdays?|" + wday + ")(?![a-z])";
    const Y4 = "(\\d{4})", Y = "(\\d{1,4})", M = "(1[0-2]|0?\\d)", M2 = "(1[0-2]|0\\d)", D = "([0-2]?\\d|3[01])", D2 = "([0-2]\\d|3[01])";
    const Dth = D + "(?:st|nd|rd|th)?", H = "([01]?\\d|2[0-4])", H2 = "([01]\\d|2[0-4])", I = "([0-5]?\\d)", I2 = "([0-5]\\d)", S2 = "([0-5]\\d|60)";
    const G = "[ \\t.-]*", TIME = "t?" + H + "[:.]" + I2 + "(?:[:.]" + S2 + "(?:\\.(\\d+))?)?(?!\\d)";

    // One entry per form: the longest match at a position counts, the first of equal ones.
    let FORMS = null;
    function form(source, use) { FORMS.push([new RegExp(source, "iy"), use]); }
    function setTime(p, h, i, s, us) {
        if (p.hasTime) return "Double time specification";
        p.hasTime = true;
        p.h = Number(h); p.i = Number(i || 0); p.s = Number(s || 0);
        p.us = us ? Number((us + "000000").slice(0, 6)) : 0;
        return null;
    }
    function noTime(p) { p.hasTime = false; p.h = p.i = p.s = p.us = 0; }
    function setDate(p, y, m, d) {
        if (p.hasDate) return "Double date specification";
        p.hasDate = true;
        if (y !== null) {
            p.y = Number(y);
            if (y.length < 4 && p.y < 100) p.y += p.y < 70 ? 2000 : 1900;
        }
        if (m !== null) p.m = typeof m === "number" ? m : MONTHS[m.toLowerCase()] || Number(m);
        if (d !== null) p.d = Number(d);
        return null;
    }
    function addUnits(p, n, name, behaviour, counted) {
        const u = name.toLowerCase(), rel = p.rel;
        p.hasRel = true;
        if (/^(ms|msec|milli)/.test(u)) rel.us += n * 1000;
        else if (/^(usec|micro)/.test(u)) rel.us += n;
        else if (/^sec/.test(u)) rel.s += n;
        else if (/^min/.test(u)) rel.i += n;
        else if (/^hour/.test(u)) rel.h += n;
        else if (/^days?$/.test(u)) rel.d += n;
        else if (/^weekdays?$/.test(u)) { p.workdays = n; if (!counted) noTime(p); }
        else if (/^week/.test(u)) rel.d += 7 * n;
        else if (/^fort/.test(u)) rel.d += 14 * n;
        else if (/^months?$/.test(u)) rel.m += n;
        else if (/^year/.test(u)) rel.y += n;
        else {
            if (!counted) noTime(p);
            rel.d += (n > 0 ? n - 1 : n) * 7;
            p.weekday = weekdayOf(u);
            p.behaviour = behaviour;
        }
    }
    function weekdayOf(text) { return DAYS.findIndex(function (d) { return d.startsWith(text.slice(0, 3).toLowerCase()); }); }

    function setZone(p, zone) {
        if (p.tz !== null) return "Double timezone specification";
        p.tz = zone;
        return null;
    }

    // Filled at the first use: a program without dates has no need of it.
    function loadForms() {
        FORMS = [];
        form("@(-?\\d+)(?:\\.(\\d{0,6}))?", function (p, m) {
            p.y = 1970; p.m = 1; p.d = 1; p.h = p.i = p.s = 0;
            p.us = 0;
            p.hasRel = p.hasDate = true;
            p.rel.s += Number(m[1]);
            if (m[2]) p.rel.us = Number((m[2] + "000000").slice(0, 6)) * (m[1][0] === "-" ? -1 : 1);
            p.tz = "+00:00";
            p.isStamp = true;
            return null;
        });
        form("now(?![a-z])", function () { return null; });
        form("(?:today|midnight)(?![a-z])", function (p) { noTime(p); return null; });
        form("noon(?![a-z])", function (p) { noTime(p); p.hasTime = true; p.h = 12; return null; });
        form("(tomorrow|yesterday)(?![a-z])", function (p, m) {
            noTime(p);
            p.hasRel = true;
            p.rel.d += m[1].toLowerCase() === "tomorrow" ? 1 : -1;
            return null;
        });
        form("(first|last) day of(?![a-z])", function (p, m) { p.hasRel = true; p.edge = m[1].toLowerCase() === "first" ? 1 : 2; return null; });
        form("(front|back) of " + H + "(?:[ \\t]*([ap])\\.?m\\.?)?(?![a-z\\d])", function (p, m) {
            const h = m[3] ? Number(m[2]) % 12 + (m[3].toLowerCase() === "p" ? 12 : 0) : Number(m[2]);
            noTime(p);
            return m[1].toLowerCase() === "back" ? setTime(p, h, 15) : setTime(p, h - 1, 45);
        });
        form(count + "[ \\t]+" + wday + "[ \\t]+of(?![a-z])", function (p, m) {
            noTime(p);
            p.hasRel = true;
            p.nth = [COUNTS[m[1].toLowerCase()], weekdayOf(m[2])];
            return null;
        });
        form("(1[0-2]|0?[1-9])(?:[:.]" + I2 + "(?:[:.]" + S2 + ")?)?[ \\t]*([ap])\\.?m\\b\\.?", function (p, m) {
            return setTime(p, Number(m[1]) % 12 + (m[4].toLowerCase() === "p" ? 12 : 0), m[2], m[3]);
        });
        form(TIME, function (p, m) { return setTime(p, m[1], m[2], m[3], m[4]); });
        // Four digits are a time, and the year if the time is known or it cannot be one.
        form("t?" + H2 + I2, function (p, m) {
            if (!p.hasTime) return setTime(p, m[1], m[2]);
            p.y = Number(m[1] + m[2]);
            return null;
        });
        form("t" + H2 + I2 + S2, function (p, m) { return setTime(p, m[1], m[2], m[3]); });
        form(M + "/" + D, function (p, m) { return setDate(p, null, m[1], m[2]); });
        form(M + "/" + D + "/" + Y, function (p, m) { return setDate(p, m[3], m[1], m[2]); });
        form(Y4 + "/" + M + "/" + D + "/?", function (p, m) { return setDate(p, m[1], m[2], m[3]); });
        form("([+-]?\\d{4})-" + M2 + "-" + D2, function (p, m) { return setDate(p, m[1], m[2], m[3]); });
        form(Y4 + "-" + M, function (p, m) { return setDate(p, m[1], m[2], "1"); });
        form(Y + "-" + M + "-" + D, function (p, m) { return setDate(p, m[1], m[2], m[3]); });
        form(D + "[.\\t-]" + M + "[.-]" + Y4, function (p, m) { return setDate(p, m[3], m[2], m[1]); });
        form(D + "[.\\t]" + M + "\\.(\\d{2})", function (p, m) { return setDate(p, m[3], m[2], m[1]); });
        form(Y4 + M2 + D2, function (p, m) { return setDate(p, m[1], m[2], m[3]); });
        form(Y4 + M2 + D2 + "t?" + H2 + ":?" + I2 + ":?" + S2, function (p, m) {
            return setDate(p, m[1], m[2], m[3]) || setTime(p, m[4], m[5], m[6]);
        });
        form(Y4 + ":" + M2 + ":" + D2 + " " + H2 + ":" + I2 + ":" + S2, function (p, m) {
            return setDate(p, m[1], m[2], m[3]) || setTime(p, m[4], m[5], m[6]);
        });
        form(Dth + G + mon + G + Y, function (p, m) { return setDate(p, m[3], m[2], m[1]); });
        form(mon + G + Y4, function (p, m) { return setDate(p, m[2], m[1], "1"); });
        form(Y4 + G + mon, function (p, m) { return setDate(p, m[1], m[2], "1"); });
        form(mon + G + D + "[,.stndrh\\t ]+" + Y, function (p, m) { return setDate(p, m[3], m[1], m[2]); });
        form(mon + G + D + "(?:[,.stndrh\\t ]+|$)", function (p, m) { return setDate(p, null, m[1], m[2]); });
        form(mon + G + D + "[,.stndrh\\t ]+" + TIME, function (p, m) {
            return setDate(p, null, m[1], m[2]) || setTime(p, m[3], m[4], m[5], m[6]);
        });
        form(Dth + G + mon, function (p, m) { return setDate(p, null, m[2], m[1]); });
        form(mon + "-" + D2 + "-" + Y, function (p, m) { return setDate(p, m[3], m[1], m[2]); });
        form(Y + "-" + mon + "-" + D2, function (p, m) { return setDate(p, m[1], m[2], m[3]); });
        form(D + "/" + mon + "/" + Y4 + ":" + H2 + ":" + I2 + ":" + S2, function (p, m) {
            return setDate(p, m[3], m[2], m[1]) || setTime(p, m[4], m[5], m[6]);
        });
        form(Y4 + "[.-]?(\\d{3})(?!\\d)", function (p, m) { return setDate(p, m[1], 1, m[2]); });
        form(Y4 + "-?w([0-4]\\d|5[0-3])(?:-?([0-7]))?", function (p, m) {
            const at = isoDate(Number(m[1]), Number(m[2]), m[3] === undefined ? 1 : Number(m[3]));
            return setDate(p, m[1], 1, String(at));
        });
        form(Y4, function (p, m) { p.y = Number(m[1]); return null; });
        form(mon + "(?![a-z])", function (p, m) { return setDate(p, null, m[1], null); });
        form("ago(?![a-z])", function (p) {
            const rel = p.rel;
            for (const k of Object.keys(rel)) rel[k] = -rel[k];
            if (p.weekday !== null) p.weekday = p.weekday === 0 ? -7 : -p.weekday;
            if (p.workdays) p.workdays = -p.workdays;
            return null;
        });
        form(wday, function (p, m) {
            p.hasRel = true;
            noTime(p);
            p.weekday = weekdayOf(m[1]);
            if (p.behaviour !== 2) p.behaviour = 1;
            return null;
        });
        // `friday next week` is a day of that week. Without a day it is the Monday.
        form("(next|last|previous|this)[ \\t]+week(?![a-z])", function (p, m) {
            p.hasRel = true;
            p.rel.d += 7 * COUNTS[m[1].toLowerCase()];
            p.behaviour = 2;
            if (p.weekday === null) p.weekday = 1;
            return null;
        });
        form(count + "[ \\t]+" + unit, function (p, m) {
            addUnits(p, COUNTS[m[1].toLowerCase()], m[2], m[1].toLowerCase() === "this" ? 1 : 0, false);
            return null;
        });
        form("([+-]*)[ \\t]*(\\d{1,13})[ \\t]*" + unit, function (p, m) {
            const minus = m[1].split("-").length % 2 === 0;
            addUnits(p, minus ? -Number(m[2]) : Number(m[2]), m[3], 0, true);
            return null;
        });
        form("(?:gmt|utc)?([+-])" + H + "(?::?" + I2 + ")?(?::?" + I2 + ")?", function (p, m) {
            return setZone(p, m[1] + m[2].padStart(2, "0") + ":" + (m[3] || "00") + (m[4] && m[4] !== "00" ? ":" + m[4] : ""));
        });
        form("\\(?([a-z]+(?:[_/][a-z]+)+(?:[+-]\\d{1,2})?|[a-z]+)\\)?", function (p, m) {
            const name = m[1], hours = ZONES[name.toLowerCase()];
            if (hours === undefined) {
                if (!name.includes("/") || !rt._isZone(name)) return "The timezone could not be found in the database";
                return setZone(p, name);
            }
            const min = Math.abs(hours) * 60;
            return setZone(p, /^(utc|gmt|z)$/i.test(name) ? name.toUpperCase()
                : (hours < 0 ? "-" : "+") + String(Math.floor(min / 60)).padStart(2, "0") + ":" + String(min % 60).padStart(2, "0"));
        });
    }

    // What the text says: fields that it does not name are null.
    function scan(text) {
        const p = {
            y: null, m: null, d: null, h: null, i: null, s: null, us: null, tz: null,
            hasDate: false, hasTime: false, hasRel: false, rel: { y: 0, m: 0, d: 0, h: 0, i: 0, s: 0, us: 0 },
            isStamp: false, weekday: null, behaviour: 0, workdays: 0, edge: 0, nth: null, error: null,
        };
        if (FORMS === null) loadForms();
        let at = 0;
        while (at < text.length) {
            const c = text.charAt(at);
            if (c === " " || c === "\t" || c === "," || c === "." || c === "\n") { at++; continue; }
            let best = null, use = null;
            for (const f of FORMS) {
                f[0].lastIndex = at;
                const m = f[0].exec(text);
                if (m !== null && (best === null || m[0].length > best[0].length)) { best = m; use = f[1]; }
            }
            const why = best === null ? "Unexpected character" : use(p, best);
            if (why !== null) { p.error = "at position " + at + " (" + c + "): " + why; return p; }
            at += best[0].length;
        }
        if (text === "") p.error = 'at position 0 ( ): Unexpected character';
        return p;
    }

    // The day of January that the ISO week and weekday are.
    function isoDate(year, week, day) {
        const dow = ((dayNumber(year, 1, 1) + 4) % 7 + 7) % 7;
        return 1 + (0 - (dow > 4 ? dow - 7 : dow)) + (week - 1) * 7 + day;
    }
    rt._isoDate = isoDate;
    function weekdayAt(w) { return ((dayNumber(w[0], w[1], w[2]) + 4) % 7 + 7) % 7; }

    // Moves the wall time `w` by what `p` says. A weekday comes after the days have moved.
    function move(p, w) {
        const rel = p.rel;
        if (p.nth !== null) {
            const n = p.nth[0];
            w[0] += rel.y;
            w[1] += rel.m + (n < 0 ? 1 : 0);
            w[2] = 1;
            const ahead = ((p.nth[1] - weekdayAt(w)) % 7 + 7) % 7;
            w[2] += ahead + (n < 0 ? n : n - 1) * 7 + rel.d;
        } else {
            if (p.weekday !== null) {
                const day = p.weekday, now = weekdayAt(w);
                if (p.behaviour === 2) {
                    w[2] += (day === 0 ? 7 : day) - (now === 0 ? 7 : now);
                } else if (day < 0) {
                    w[2] -= 7 - (-day - now);
                } else {
                    let ahead = day - now;
                    if ((rel.d < 0 && ahead < 0) || (rel.d >= 0 && ahead <= -p.behaviour)) ahead += 7;
                    w[2] += ahead;
                }
            }
            w[0] += rel.y; w[1] += rel.m; w[2] += rel.d;
        }
        if (p.edge === 1) w[2] = 1;
        else if (p.edge === 2) { w[1]++; w[2] = 0; }
        const step = p.workdays < 0 ? -1 : 1;
        for (let left = Math.abs(p.workdays); left > 0;) {
            w[2] += step;
            const day = weekdayAt(w);
            if (day !== 0 && day !== 6) left--;
        }
    }

    // The time that `text` means in zone `tz`, from the time `ts`. `modify`: a date keeps the time of day.
    rt._parseDate = function (text, tz, ts, us, modify) {
        const quick = /^(\d{4})-(\d\d)-(\d\d)(?:[ T](\d\d):(\d\d)(?::(\d\d))?)?$/.exec(text);
        if (quick !== null && !modify) {
            const w = [Number(quick[1]), Number(quick[2]), Number(quick[3]), Number(quick[4] || 0), Number(quick[5] || 0), Number(quick[6] || 0)];
            if (w[1] >= 1 && w[1] <= 12 && w[2] >= 1 && w[2] <= 31 && w[3] < 24 && w[4] < 60 && w[5] < 60) {
                return { ok: true, ts: toStamp(w, tz, null), us: 0, tz: tz };
            }
        }
        const p = scan(text.trim() === "" && text !== "" ? "now" : text);
        if (p.error !== null) return { ok: false, ts: 0, us: 0, tz: tz, error: p.error };
        // The zone in the text is the zone of the result, also for the fields that come from `ts`.
        const zone = p.tz !== null && (!modify || p.isStamp) ? p.tz : tz;
        const w = toWall(ts, tz);
        const given = [p.y, p.m, p.d, p.h, p.i, p.s];
        if (given.some(function (v) { return v !== null; }) && !(modify && p.h === null)) us = 0;
        if (p.hasDate && !p.hasTime && !modify) { w[3] = w[4] = w[5] = 0; }
        for (let k = 0; k < 6; k++) if (given[k] !== null) w[k] = given[k];
        if (p.us !== null) us = p.us;
        move(p, w);
        w[3] += p.rel.h; w[4] += p.rel.i; w[5] += p.rel.s;
        us += p.rel.us;
        const carry = Math.floor(us / 1000000);
        w[5] += carry;
        return { ok: true, ts: toStamp(w, zone, modify ? ts : null), us: us - carry * 1000000, tz: zone };
    };

    // ---- Intervals ----
    const FIELDS = ["y", "m", "d", "h", "i", "s"];
    function intervalClass() { return rt.resolveClass("DateInterval"); }
    function makeInterval(values, us, invert, days) {
        const iv = rt.allocInstance(intervalClass());
        FIELDS.forEach(function (k, i) { iv.props[k] = BigInt(values[i]); });
        iv.props.f = us / 1000000;
        iv.props.invert = BigInt(invert);
        iv.props.days = days === null ? false : BigInt(days);
        return iv;
    }
    rt._toWall = toWall;
    rt._toStamp = toStamp;
    rt._dateDiff = function (a, aUs, b, bUs, aZone, bZone, absolute) {
        const swap = a > b || (a === b && aUs > bUs);
        const one = swap ? b : a, two = swap ? a : b, oneZone = swap ? bZone : aZone, twoZone = swap ? aZone : bZone;
        const from = toWall(one, oneZone), to = toWall(two, twoZone);
        const seconds = function (w) { return w[3] * 3600 + w[4] * 60 + w[5]; };
        const r = to.map(function (v, i) { return v - from[i]; });
        let us = swap ? aUs - bUs : bUs - aUs;
        const early = seconds(to) < seconds(from) || (seconds(to) === seconds(from) && us < 0);
        let days = dayNumber(to[0], to[1], to[2]) - dayNumber(from[0], from[1], from[2]) - (early ? 1 : 0);
        if (us < 0) { us += 1000000; r[5]--; }
        const moved = offsetAt(twoZone, two) - offsetAt(oneZone, one);
        if (oneZone !== twoZone) {
            r[5] -= moved;
            days = Math.floor((two - one) / 86400);
        } else if (moved > 0 ? offsetAt(twoZone, two - (two - one + moved) % 86400) !== offsetAt(twoZone, two) : moved < 0 && two - one < 86400) {
            // The clocks changed within the part of a day that is left over: count the hours that passed.
            r[5] -= moved;
        }
        const carry = function (i, size) { const n = Math.floor(r[i] / size); r[i] -= n * size; r[i - 1] += n; };
        carry(5, 60); carry(4, 60); carry(3, 24); carry(1, 12);
        // Days are borrowed from the months before the later date, or from the earlier date on if inverted.
        let y = swap ? from[0] : to[0], m = swap ? from[1] : to[1];
        while (r[2] < 0) {
            if (!swap && --m < 1) { m = 12; y--; }
            r[2] += daysIn(y, m);
            r[1]--;
            if (swap && ++m > 12) { m = 1; y++; }
        }
        carry(1, 12);
        return makeInterval(r, us, swap && !absolute ? 1 : 0, days);
    };
    // Adds an interval: years to days on the calendar, then the time that passes.
    rt._addInterval = function (ts, us, tz, iv, sign) {
        const said = iv.__said, p = iv.props;
        if (said && sign < 0) return [ts, us]; // PHP cannot subtract `next weekday` and the like.
        const num = function (k) { return Number(rt.toInt(rt.deref(p[k]) || 0n)); };
        if (num("invert") !== 0) sign = -sign;
        const w = toWall(ts, tz);
        if (said) {
            move(said, w);
        } else {
            w[0] += sign * num("y"); w[1] += sign * num("m"); w[2] += sign * num("d");
        }
        ts = said || num("y") || num("m") || num("d") ? toStamp(w, tz, ts) : ts;
        ts += sign * (num("h") * 3600 + num("i") * 60 + num("s"));
        us += sign * Math.round(Number(rt.deref(p.f) || 0) * 1000000);
        const carry = Math.floor(us / 1000000);
        return [ts + carry, us - carry * 1000000];
    };
    // "P1Y2M3DT4H5M6S" or "P0001-02-03T04:05:06" as six numbers, or null.
    function parseSpec(spec) {
        const m = /^P(?=.)(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)W)?(?:(\d+)D)?(?:T(?=.)(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$/.exec(spec);
        if (m) return [m[1], m[2], Number(m[3] || 0) * 7 + Number(m[4] || 0), m[5], m[6], m[7]].map(function (v) { return Number(v || 0); });
        const full = /^P(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)$/.exec(spec);
        return full ? full.slice(1).map(Number) : null;
    }
    function formatInterval(iv, fmt) {
        const num = function (k) { return Number(rt.toInt(rt.deref(iv.props[k]) || 0n)); };
        const invert = num("invert") !== 0;
        const us = Math.round(Number(rt.deref(iv.props.f) || 0) * 1000000);
        return fmt.replace(/%([a-zA-Z%]|$)/g, function (all, c) {
            const lo = c.toLowerCase();
            if (c === "a") { const d = rt.deref(iv.props.days); return d === false || d === null ? "(unknown)" : rt.toStr(d); }
            if (FIELDS.includes(lo)) {
                const v = num(lo);
                return c === lo ? String(v) : (v < 0 ? "-" : "") + String(Math.abs(v)).padStart(v < 0 ? 1 : 2, "0");
            }
            if (c === "f") return String(us);
            if (c === "F") return String(us).padStart(6, "0");
            if (c === "R") return invert ? "-" : "+";
            if (c === "r") return invert ? "-" : "";
            return c === "%" || c === "" ? c : all;
        });
    }
    function fromText(text) {
        const p = scan(text);
        if (p.error !== null) return p.error;
        const rel = p.rel;
        const iv = makeInterval([rel.y, rel.m, rel.d, rel.h, rel.i, rel.s], rel.us, 0, null);
        iv.props.from_string = true;
        iv.__text = text;
        if (p.weekday !== null || p.nth !== null || p.workdays !== 0) iv.__said = p;
        return iv;
    }
    // The fields of a saved interval.
    function restore(iv) {
        const text = rt.deref(iv.props.date_string);
        if (typeof text !== "string") return;
        delete iv.props.date_string;
        const made = fromText(text);
        if (typeof made === "string") return;
        Object.assign(iv.props, made.props);
        iv.__text = text;
        iv.__said = made.__said;
    }
    rt.registerLazyClass(["dateinterval"], function () {
        const zero = function (name) { return { name: name, vis: 0, hasDefault: true, defaultVal: 0n }; };
        R.defClass({
            name: "DateInterval", kind: "class",
            props: FIELDS.map(zero).concat([
                { name: "f", vis: 0, hasDefault: true, defaultVal: 0 },
                zero("invert"),
                { name: "days", vis: 0, hasDefault: true, defaultVal: false },
                { name: "from_string", vis: 0, hasDefault: true, defaultVal: false },
            ]),
            view: function (iv) {
                if (iv.__text === undefined) return iv.props;
                const props = Object.create(null);
                props.from_string = true;
                props.date_string = iv.__text;
                return props;
            },
            methods: [
                {
                    name: "__construct", vis: 0,
                    builtin: function (spec) {
                        const text = rt.toStr(spec), v = parseSpec(text);
                        if (v === null) rt.throwError("DateMalformedIntervalStringException", "Unknown or bad format (" + text + ")");
                        for (let i = 0; i < 6; i++) this.props[FIELDS[i]] = BigInt(v[i]);
                    }
                },
                { name: "format", vis: 0, builtin: function (fmt) { return formatInterval(this, rt.toStr(fmt)); } },
                { name: "__wakeup", vis: 0, builtin: function () { restore(this); return null; } },
                {
                    name: "__set_state", vis: 0, isStatic: true,
                    builtin: function (arr) {
                        const iv = rt.allocInstance(intervalClass());
                        for (const [k, v] of rt.toArray(arr).m) iv.props[rt.toStr(k)] = rt.deref(v);
                        restore(iv);
                        return iv;
                    }
                },
                {
                    name: "createFromDateString", vis: 0, isStatic: true,
                    builtin: function (text) {
                        text = rt.toStr(text);
                        const iv = fromText(text);
                        if (typeof iv === "string") rt.throwError("DateMalformedIntervalStringException", "Unknown or bad format (" + text + ") " + iv);
                        return iv;
                    }
                },
            ],
        });
    });
    rt.regFn("date_interval_create_from_date_string", function (text) {
        const iv = fromText(rt.toStr(text));
        return typeof iv === "string" ? false : iv;
    });

    // ---- Periods ----
    // The dates of a period, as DateTime or DateTimeImmutable objects like its start.
    function periodDates(p) {
        const out = rt.makeArr();
        const start = p.props.start, end = rt.deref(p.props.end), iv = rt.deref(p.props.interval);
        const last = end === null ? Number(p.__count) : Infinity;
        const tz = start.__tz && start.__tz.__name ? start.__tz.__name : start.__tzName || "UTC";
        let at = [start.__ts, start.__us || 0];
        const within = function () {
            if (end === null) return true;
            if (at[0] !== end.__ts) return at[0] < end.__ts;
            return at[1] < (end.__us || 0) || (at[1] === (end.__us || 0) && p.props.include_end_date);
        };
        for (let n = 0; n <= last && within(); n++) {
            if (n > 0 || p.props.include_start_date) {
                const d = R.cloneObj(start);
                d.__ts = at[0]; d.__us = at[1];
                rt.arrPushInPlace(out, d);
            }
            const next = rt._addInterval(at[0], at[1], tz, iv, 1);
            if (next[0] === at[0] && next[1] === at[1] && end !== null) break;
            at = next;
        }
        return out;
    }
    rt.registerLazyClass(["dateperiod"], function () {
        const field = function (name, value) { return { name: name, vis: 0, hasDefault: true, defaultVal: value }; };
        R.defClass({
            name: "DatePeriod", kind: "class", implements: ["IteratorAggregate"],
            consts: [
                { name: "EXCLUDE_START_DATE", vis: 0, val: 1n },
                { name: "INCLUDE_END_DATE", vis: 0, val: 2n },
            ],
            props: [field("start", null), field("current", null), field("end", null), field("interval", null),
                field("recurrences", 1n), field("include_start_date", true), field("include_end_date", false)],
            methods: [
                {
                    name: "__construct", vis: 0,
                    builtin: function (start, interval, end, options) {
                        start = rt.deref(start); interval = rt.deref(interval); end = rt.deref(end);
                        const flags = options === undefined ? 0 : Number(rt.toInt(options));
                        const isDate = function (d) { return d !== null && typeof d === "object" && d.__ts !== undefined; };
                        if (!isDate(start) || !interval || interval.cls !== intervalClass() || !(isDate(end) || typeof end === "bigint")) {
                            rt.throwError("TypeError", "DatePeriod::__construct() accepts (DateTimeInterface, DateInterval, int [, int]), or (DateTimeInterface, DateInterval, DateTime [, int]), or (string [, int]) as arguments");
                        }
                        if (typeof end === "bigint" && end < 1n) {
                            rt.throwError("DateMalformedPeriodStringException", "DatePeriod::__construct(): Recurrence count must be greater or equal to 1 and lower than 2147483639");
                        }
                        const p = this.props, withStart = (flags & 1) === 0, withEnd = (flags & 2) !== 0;
                        p.start = R.cloneObj(start);
                        p.interval = R.cloneObj(interval);
                        p.end = typeof end === "bigint" ? null : R.cloneObj(end);
                        p.include_start_date = withStart;
                        p.include_end_date = withEnd;
                        this.__count = typeof end === "bigint" ? end : 0n;
                        p.recurrences = this.__count + (withStart ? 1n : 0n) + (withEnd ? 1n : 0n);
                    }
                },
                { name: "getStartDate", vis: 0, builtin: function () { return R.cloneObj(this.props.start); } },
                { name: "getEndDate", vis: 0, builtin: function () { return this.props.end === null ? null : R.cloneObj(this.props.end); } },
                { name: "getDateInterval", vis: 0, builtin: function () { return R.cloneObj(this.props.interval); } },
                { name: "getRecurrences", vis: 0, builtin: function () { return this.__count === 0n ? null : this.__count; } },
                { name: "getIterator", vis: 0, builtin: function () { return R.newObj("ArrayIterator", [periodDates(this)], null, null, null, false); } },
            ],
        });
    });
})(__zipp_php);
