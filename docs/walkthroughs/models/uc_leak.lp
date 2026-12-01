\ uc_leak.lp: an enormous M against a minimum output of 0.5 MW
Minimize
 cost: 30 p + 500 u
Subject To
 demand: p >= 0.5
 cap: p - 10000000 u <= 0
Bounds
 0 <= p <= 1
Binary
 u
End
