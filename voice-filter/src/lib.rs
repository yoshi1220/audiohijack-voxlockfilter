//! Gain-only recording test. Never route this unfiltered signal to a meeting.
//! Adapted from the cargo-truce v7.0.2 scaffold. See THIRD-PARTY.txt.
use truce::prelude::*;
use truce_gui_types::layout::{GridLayout, knob, widgets};

#[derive(Params)]
pub struct VoiceFilterParams {
    #[param(
        name = "Gain",
        range = "linear(-60, 6)",
        unit = "dB",
        smooth = "exp(5)"
    )]
    pub gain: FloatParam,
}

use VoiceFilterParamsParamId as P;

#[derive(Default)]
pub struct VoiceFilter;

impl PluginLogic for VoiceFilter {
    type Params = VoiceFilterParams;
    type DspState = Self;

    fn process(
        _state: &mut Self::DspState,
        params: &Self::Params,
        buffer: &mut AudioBuffer,
        _events: &EventList,
        _context: &mut ProcessContext,
    ) -> ProcessStatus {
        let paired = buffer.channels();
        for ch in paired..buffer.num_output_channels() {
            buffer.output(ch).fill(0.0);
        }
        for i in 0..buffer.num_samples() {
            // Advance the smoother once per frame, shared by all channels.
            let gain = db_to_linear(params.gain.read());
            for ch in 0..paired {
                let (inp, out) = buffer.io(ch);
                let sample = inp[i] * gain;
                out[i] = if sample.is_finite() { sample } else { 0.0 };
            }
        }
        ProcessStatus::Normal
    }

    fn editor(params: Arc<VoiceFilterParams>) -> Box<dyn Editor> {
        truce_gui::default_editor(
            params,
            GridLayout::build(vec![widgets(vec![knob(P::Gain, "Gain")])]),
        )
    }
}

truce::plugin! {
    logic: VoiceFilter,
    params: VoiceFilterParams,
}

truce::enable_rt_paranoid!();

#[cfg(test)]
mod tests {
    use super::*;

    fn render<'a>(
        params: &VoiceFilterParams,
        inputs: &'a [&'a [f32]],
        outputs: &'a mut [&'a mut [f32]],
        frames: usize,
    ) {
        VoiceFilter::process(
            &mut VoiceFilter,
            params,
            &mut AudioBuffer::from_slices_checked(inputs, outputs, frames),
            &EventList::default(),
            &mut ProcessContext::new(
                &TransportInfo::default(),
                48000.0,
                frames,
                &mut EventList::default(),
            ),
        );
    }

    #[test]
    fn gain_changes_both_channels_without_mixing_them() {
        let params = VoiceFilterParams::default();
        params.set_sample_rate(48000.0);
        for (db, scale) in [(0.0, 1.0), (-20.0, 0.1)] {
            params.gain.set_value(db);
            params.snap_smoothers();
            let mut left = [0.0; 256];
            let mut right = [0.0; 256];
            render(
                &params,
                &[&[0.5; 256], &[-0.25; 256]],
                &mut [&mut left, &mut right],
                256,
            );
            assert!(left.iter().all(|x| (x - 0.5 * scale).abs() < 1e-5));
            assert!(right.iter().all(|x| (x + 0.25 * scale).abs() < 1e-5));
        }
    }

    #[test]
    fn clears_unmatched_outputs_only_in_the_active_range() {
        let params = VoiceFilterParams::default();
        params.set_sample_rate(48000.0);
        for frames in [0, 1, 17, 255, 256, 511] {
            let mut left = [1.0; 512];
            let mut right = [1.0; 512];
            render(
                &params,
                &[&[0.25; 512]],
                &mut [&mut left, &mut right],
                frames,
            );
            assert!(left[..frames].iter().all(|&x| x == 0.25));
            assert!(right[..frames].iter().all(|&x| x == 0.0));
            assert_eq!((left[frames], right[frames]), (1.0, 1.0));
            render(&params, &[], &mut [&mut left], frames);
            assert!(left[..frames].iter().all(|&x| x == 0.0));
        }
    }

    #[test]
    fn non_finite_samples_do_not_reach_outputs() {
        let params = VoiceFilterParams::default();
        params.set_sample_rate(48000.0);
        params.gain.set_value(6.0);
        params.snap_smoothers();
        let mut output = [1.0; 5];
        render(
            &params,
            &[&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, 0.25]],
            &mut [&mut output],
            5,
        );
        assert_eq!(&output[..4], &[0.0; 4]);
        assert!((output[4] - 0.25 * db_to_linear(6.0)).abs() < 1e-5);
    }

    #[test]
    fn smoothing_is_shared_by_channels_and_continuous_across_blocks() {
        let params = VoiceFilterParams::default();
        params.set_sample_rate(48000.0);
        params.gain.set_value(-20.0);
        let mut left = [0.0; 257];
        let mut right = [0.0; 257];
        render(
            &params,
            &[&[1.0; 257], &[1.0; 257]],
            &mut [&mut left, &mut right],
            257,
        );
        assert_eq!(left, right);
        assert!(left[0] > left[256]);
        let mono = VoiceFilterParams::default();
        mono.set_sample_rate(48000.0);
        mono.gain.set_value(-20.0);
        let mut split = [0.0; 257];
        for chunk in split.chunks_mut(61) {
            let len = chunk.len();
            render(&mono, &[&[1.0; 61]], &mut [chunk], len);
        }
        assert_eq!(left, split);
    }

    #[cfg(all(feature = "au", feature = "rt-paranoid"))]
    #[test]
    fn au_processing_does_not_allocate() {
        assert_eq!(truce_au::rt_paranoid_smoke::<Plugin>(), 0);
    }
}
