\ uc_leak_tight.lp: uc_leak.lp with M = 1
Minimize
 cost: 30 p + 500 u
Subject To
 demand: p >= 0.5
 cap: p - 1 u <= 0
Bounds
 0 <= p <= 1
Binary
 u
End
