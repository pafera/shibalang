# Sort records with a closure

Read standard input. The first line is the header `name,dept,age,score` and is skipped. Every following line is one record: a name, a department (both ASCII without commas or spaces), an age and a score (non-negative integers), separated by commas. Names are unique.

Sort the records by passing a comparison closure (a lambda) to the language's sort routine. Print:

1. `by score:` and then every record sorted by score from highest to lowest, equal scores by name in increasing alphabetical (byte) order;
2. `by dept, age:` and then every record sorted by department ascending, then age ascending, then name ascending;
3. `best per dept:` and then one line per department, in increasing alphabetical order, `DEPT NAME SCORE` naming the record with the highest score in that department (on a tie, the alphabetically first name);
4. `mean score M`, the mean of all scores with exactly 2 digits after the decimal point.

A record line in parts 1 and 2 is `NAME DEPT AGE SCORE` separated by single spaces. Output nothing else.
