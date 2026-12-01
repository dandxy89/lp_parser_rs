\ Three-unit commitment with deliberately loose big-M rows: every finding below is real, none is staged.
Minimize
 cost: 10 p1 + 10 p2 + 10 p3 + 500 s2 + 500 s3
     + 50 u1 + 50 u2 + 50 u3 + 5 ut + trim
     + a + b + c + 20 v + g + q + r
Subject To
 demand: p1 + p2 + p3 >= 600
 max_1: p1 - 1000 u1 <= 0
 max_2: p2 - 1000 u2 <= 0
 max_3: p3 - 1000 u3 <= 0
 min_1: p1 - 100 u1 >= 0
 min_2: p2 - 100 u2 >= 0
 min_3: p3 - 100 u3 >= 0
 start_2: s2 - u2 + u1 >= 0
 start_3: s3 - u3 + u2 >= 0
 ramp: q - r - 1000 w <= 0
 trim_link: trim - 10000000 ut <= 0
 trim_floor: trim >= 0.5
 agg_link: a + b + c - 300 v <= 0
 agg_need: a + b + c >= 150
 wide_need: g >= 1
Bounds
 p1 <= 400
 p2 <= 400
 p3 <= 400
 trim <= 1
 a <= 100
 b <= 100
 c <= 100
 g <= 100000
General
 g
Binary
 u1 u2 u3 s2 s3 ut v w
End
