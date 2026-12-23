# Convert between HTTP and RFC 3339 dates

Read all of standard input. Each line is `KIND TEXT`, where `KIND` is `http` or `rfc3339` and `TEXT` is the rest of the line. Skip empty lines.

An `http` date has the exact form `Www, DD Mon YYYY HH:MM:SS GMT`, for example `Sun, 06 Nov 1994 08:49:37 GMT`. An `rfc3339` date has the form `YYYY-MM-DDTHH:MM:SS` followed by either `Z` or an offset `+HH:MM` or `-HH:MM`, for example `2026-11-06T12:00:00+02:00`. There are no fractional seconds.

For an `http` line print the same instant as an RFC 3339 date in UTC (`YYYY-MM-DDTHH:MM:SSZ`). For an `rfc3339` line print the same instant as an HTTP date in GMT, with the correct weekday and month names (`Mon Tue Wed Thu Fri Sat Sun`, `Jan` to `Dec`). The weekday in an `http` input is not checked.

A line whose text does not have the exact form, or names a date or time that does not exist (month 1 to 12, a day that exists in that month in the Gregorian calendar, hour 0 to 23, minute and second 0 to 59, offset hours 0 to 23 and offset minutes 0 to 59), prints `error` instead. Years are 4 digits, and the instants in the input all fall between the years 1970 and 9999 in UTC.

Output nothing else.
