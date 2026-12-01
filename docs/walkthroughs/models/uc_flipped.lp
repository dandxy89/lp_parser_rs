\ uc_flipped.lp: the same capacity links written with an "off" switch (off_g = 1 forces p_g = 0)
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 500 off_1 + 450 off_2 + 400 off_3
Subject To
 demand: p_1 + p_2 + p_3 >= 350
 cap_1: p_1 + 2000 off_1 <= 2000
 cap_2: p_2 + 2000 off_2 <= 2000
 cap_3: p_3 + 2000 off_3 <= 2000
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
Binary
 off_1 off_2 off_3
End
