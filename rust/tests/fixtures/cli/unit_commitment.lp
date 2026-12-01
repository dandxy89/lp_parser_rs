\ Unit commitment: max_1 is tight, max_2 and max_3 have loose big-M values,
\ ramp has a big-M row over variables with no upper bound.
Minimize
 cost: 10 p1 + 10 p2 + 10 p3 + 500 s2 + 500 s3 + 50 u1 + 50 u2 + 50 u3 + q + r
Subject To
 demand1: p1 >= 150
 demand2: p2 >= 250
 demand3: p3 >= 200
 max_1: p1 - 400 u1 <= 0
 max_2: p2 - 1000 u2 <= 0
 max_3: p3 - 1000 u3 <= 0
 min_1: p1 - 100 u1 >= 0
 min_2: p2 - 100 u2 >= 0
 min_3: p3 - 100 u3 >= 0
 start_2: s2 - u2 + u1 >= 0
 start_3: s3 - u3 + u2 >= 0
 ramp: q - r - 1000 w <= 0
Bounds
 p1 <= 400
 p2 <= 400
 p3 <= 400
Binary
 u1 u2 u3 s2 s3 w
End
