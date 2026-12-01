//! Opt-in benchmark pose checkpoints, independent of the title's home-spawn saves.
//!
//! This is a scene-test tool, not a serialization of the entire simulation.
//! A pose contains the player's rigid transform, with no process pointers.
//! The Windows hook applies it using the title's own transform setter on the
//! camera update thread, so collision/spatial bookkeeping is updated too.
//! Files belong outside the source tree, next to an isolated benchmark save.

#[cfg(windows)]
mod hook;
#[cfg(windows)]
pub use hook::install;

#[derive(Clone, Debug, PartialEq)]
struct Pose {
    rotation: [[f32; 3]; 3],
    position: [f32; 3],
    camera: Option<[f32; 2]>,
}

impl Pose {
    fn validate(&self) -> Result<(), &'static str> {
        if self.camera.is_some_and(|a| !a[0].is_finite() || !a[1].is_finite()
            || a[0].abs() > 100.0 || a[1].abs() > std::f32::consts::PI) {
            return Err("invalid checkpoint camera angles");
        }
        if self.position.iter().any(|v| !v.is_finite() || v.abs() > 100_000.0) {
            return Err("invalid checkpoint position");
        }
        for (i, row) in self.rotation.iter().enumerate() {
            if row.iter().any(|v| !v.is_finite())
                || (row.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() > 0.02
            { return Err("checkpoint rotation is not normalized"); }
            for other in &self.rotation[..i] {
                if row.iter().zip(other).map(|(a,b)| a*b).sum::<f32>().abs() > 0.02 {
                    return Err("checkpoint rotation axes are not orthogonal");
                }
            }
        }
        let [a, b, c] = self.rotation;
        let determinant = a[0]*(b[1]*c[2]-b[2]*c[1])
            - a[1]*(b[0]*c[2]-b[2]*c[0]) + a[2]*(b[0]*c[1]-b[1]*c[0]);
        if (determinant - 1.0).abs() > 0.03 { return Err("checkpoint rotation is reflected"); }
        Ok(())
    }

    fn from_matrix(matrix: &[u32; 16]) -> Result<Self, &'static str> {
        let cells = matrix[15].to_le_bytes();
        let x = i16::from_le_bytes([cells[0], cells[1]]) as f32;
        let y = i16::from_le_bytes([cells[2], cells[3]]) as f32;
        let pose = Self {
            rotation: std::array::from_fn(|r| std::array::from_fn(|c| f32::from_bits(matrix[r*4+c]))),
            position: [f32::from_bits(matrix[12]) + x*32.0,
                f32::from_bits(matrix[13]) + y*32.0, f32::from_bits(matrix[14])],
            camera: None,
        };
        pose.validate()?;
        Ok(pose)
    }

    /// Preserve live row padding (the engine stores non-transform state there).
    fn apply_to(&self, matrix: &mut [u32; 16]) -> Result<(), &'static str> {
        self.validate()?;
        for r in 0..3 { for c in 0..3 { matrix[r*4+c] = self.rotation[r][c].to_bits(); } }
        let [x,y,z] = self.position;
        let cx = (x/32.0).trunc() as i16;
        let cy = (y/32.0).trunc() as i16;
        matrix[12] = (x - f32::from(cx)*32.0).to_bits();
        matrix[13] = (y - f32::from(cy)*32.0).to_bits();
        matrix[14] = z.to_bits();
        matrix[15] = u32::from(cx as u16) | (u32::from(cy as u16) << 16);
        Ok(())
    }

    fn encode(&self, build: &str) -> String {
        let version = if self.camera.is_some() { 2 } else { 1 };
        let mut text = format!("DARNER-POSE {version}\n{build}\n");
        for row in self.rotation.iter().chain(std::iter::once(&self.position)) {
            text.push_str(&format!("{} {} {}\n", row[0], row[1], row[2]));
        }
        if let Some([heading,pitch]) = self.camera { text.push_str(&format!("{heading} {pitch}\n")); }
        text
    }

    fn decode(text: &str, build: &str) -> Result<Self, &'static str> {
        if text.len() > 4096 { return Err("checkpoint is too large"); }
        let mut lines = text.lines();
        let version = lines.next();
        if !matches!(version,Some("DARNER-POSE 1"|"DARNER-POSE 2")) || lines.next() != Some(build) {
            return Err("checkpoint version or title build differs");
        }
        let numbers: Result<Vec<f32>,_> = lines.flat_map(str::split_whitespace).map(str::parse).collect();
        let numbers = numbers.map_err(|_| "invalid checkpoint number")?;
        let camera = version == Some("DARNER-POSE 2");
        if numbers.len() != if camera {14} else {12} { return Err("checkpoint has the wrong number of fields"); }
        let pose = Self {
            rotation: std::array::from_fn(|r| std::array::from_fn(|c| numbers[r*3+c])),
            position: [numbers[9], numbers[10], numbers[11]],
            camera: camera.then(||[numbers[12],numbers[13]]),
        };
        pose.validate()?;
        Ok(pose)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pose() -> Pose {
        Pose { rotation: [[1.0,0.0,0.0],[0.0,1.0,0.0],[0.0,0.0,1.0]],
            position: [-1234.5, 4567.25, 12.0], camera: None }
    }
    #[test]
    fn packed_negative_world_cells_round_trip_without_clobbering_padding() {
        let pose = pose();
        let mut matrix = [0;16];
        matrix[3] = 17; matrix[7] = 23; matrix[11] = 31;
        pose.apply_to(&mut matrix).unwrap();
        assert_eq!(Pose::from_matrix(&matrix).unwrap(), pose);
        assert_eq!([matrix[3],matrix[7],matrix[11]], [17,23,31]);
        assert_eq!(Pose::decode(&pose.encode("synthetic-build"),"synthetic-build").unwrap(),pose);
        let with_camera = Pose { camera:Some([1.25,-0.1]),..pose };
        assert_eq!(Pose::decode(&with_camera.encode("synthetic-build"),"synthetic-build").unwrap(),with_camera);
    }
    #[test]
    fn malformed_cross_build_and_non_rigid_checkpoints_are_rejected() {
        let text = pose().encode("synthetic-build");
        assert!(Pose::decode(&text,"another-build").is_err());
        assert!(Pose::decode(&(text.clone()+"0"),"synthetic-build").is_err());
        for value in [f32::NAN, f32::INFINITY, 1_000_000.0] {
            let mut p = pose(); p.position[0] = value; assert!(p.validate().is_err());
        }
        let mut p = pose(); p.rotation[0][0] = -1.0; assert!(p.validate().is_err());
        assert!(!valid_name("../save")); assert!(!valid_name("a:b"));
        assert!(valid_name("outdoor-test_1"));
    }
}
