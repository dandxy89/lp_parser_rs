\ uc_census.lp: one of each finding the static checks raise
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 500 u_1 + 450 u_2 + 400 u_3 + 20 s_2 + 2 batch
  + 3 r_1 + 4 r_2 + 5 v + 2 up + 2 down + 6 w + 7 pilot + 8 y + 8 y2 + 9 z
Subject To
 demand: p_1 + p_2 + p_3 >= 450
 cap_1: p_1 - 2000 u_1 <= 0
 cap_2: p_2 - 2000 u_2 <= 0
 cap_3: p_3 - 200 u_3 <= 0
 plant: p_1 + p_2 + p_3 - 1000 v <= 0
 start_2: s_2 - u_2 + u_1 >= 0
 crews: batch - 3 s_2 >= 0
 res_req: r_1 + r_2 >= 40
 res_cap: r_1 + r_2 <= 100
 res_loose: r_1 + 2 r_2 <= 300
 swing: up - down - 5000 w <= 0
 track: up - down - p_1 = -50
 pilot_link: pilot - 10000000 z <= 0
 pilot_min: pilot >= 0.5
 must_run: 2 y + 2 y2 >= 4
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
 0 <= pilot <= 1
Generals
 batch
Binary
 u_1 u_2 u_3 s_2 v w y y2 z
End
